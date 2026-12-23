use std::{
    collections::VecDeque,
    io::{self, Write},
};

const OUTPUT_RATE: u64 = 48_000;
const RADIUS: i64 = 32;
const TAPS: usize = 64;
const PHASES: usize = 1024;

/// Streaming, band-limited conversion to interleaved 48 kHz stereo PCM.
pub(super) struct Resampler<W: Write> {
    output: W,
    rate: u32,
    kernels: Vec<[f32; TAPS]>,
    window: VecDeque<[f32; 2]>,
    start: u64,
    received: u64,
    written: u64,
}

impl<W: Write> Resampler<W> {
    pub(super) fn new(output: W, rate: u32) -> io::Result<Self> {
        if !(7350..=96000).contains(&rate) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported sample rate",
            ));
        }
        let mut kernels = Vec::new();
        if u64::from(rate) != OUTPUT_RATE {
            let cutoff = (OUTPUT_RATE as f64 / f64::from(rate)).min(1.0) * 0.94;
            for phase in 0..PHASES {
                let fraction = phase as f64 / PHASES as f64;
                let mut kernel = [0.0; TAPS];
                let mut sum = 0.0;
                for (tap, weight) in kernel.iter_mut().enumerate() {
                    let x = tap as f64 - (RADIUS - 1) as f64 - fraction;
                    let sinc = if x.abs() < 1e-12 {
                        cutoff
                    } else {
                        (std::f64::consts::PI * cutoff * x).sin() / (std::f64::consts::PI * x)
                    };
                    let window = if x.abs() >= RADIUS as f64 {
                        0.0
                    } else {
                        0.42 + 0.5 * (std::f64::consts::PI * x / RADIUS as f64).cos()
                            + 0.08 * (2.0 * std::f64::consts::PI * x / RADIUS as f64).cos()
                    };
                    *weight = (sinc * window) as f32;
                    sum += f64::from(*weight);
                }
                for weight in &mut kernel {
                    *weight = (f64::from(*weight) / sum) as f32;
                }
                kernels.push(kernel);
            }
        }
        Ok(Self {
            output,
            rate,
            kernels,
            window: VecDeque::new(),
            start: 0,
            received: 0,
            written: 0,
        })
    }

    pub(super) fn push(&mut self, frames: &[[f32; 2]]) -> io::Result<()> {
        for &frame in frames {
            if u64::from(self.rate) == OUTPUT_RATE {
                self.write_frame(frame)?;
                continue;
            }
            self.window.push_back(frame);
            self.received = self.received.checked_add(1).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "audio stream too long")
            })?;
            while self.position().0.saturating_add(RADIUS as u64) < self.received {
                self.emit()?;
            }
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> io::Result<()> {
        if u64::from(self.rate) != OUTPUT_RATE {
            let target = (u128::from(self.received) * u128::from(OUTPUT_RATE)
                + u128::from(self.rate) / 2)
                / u128::from(self.rate);
            while u128::from(self.written) < target {
                self.emit()?;
            }
        }
        self.output.flush()
    }

    fn position(&self) -> (u64, usize) {
        let clock = u128::from(self.written) * u128::from(self.rate);
        (
            (clock / u128::from(OUTPUT_RATE)) as u64,
            ((clock % u128::from(OUTPUT_RATE)) * PHASES as u128 / u128::from(OUTPUT_RATE)) as usize,
        )
    }

    fn emit(&mut self) -> io::Result<()> {
        let (center, phase) = self.position();
        let mut frame = [0.0; 2];
        for (tap, &weight) in self.kernels[phase].iter().enumerate() {
            let index = (i128::from(center) + tap as i128 - i128::from(RADIUS - 1))
                .clamp(0, i128::from(self.received - 1)) as u64;
            let source = self.window[(index - self.start) as usize];
            frame[0] += source[0] * weight;
            frame[1] += source[1] * weight;
        }
        self.write_frame(frame)?;
        self.written += 1;
        let keep_from = self.position().0.saturating_sub((RADIUS - 1) as u64);
        while self.start < keep_from && self.window.len() > 1 {
            self.window.pop_front();
            self.start += 1;
        }
        Ok(())
    }

    fn write_frame(&mut self, frame: [f32; 2]) -> io::Result<()> {
        let sample = |value: f32| -> [u8; 2] {
            ((value * 32768.0).round().clamp(-32768.0, 32767.0) as i16).to_le_bytes()
        };
        let left = sample(frame[0]);
        let right = sample(frame[1]);
        self.output
            .write_all(&[left[0], left[1], right[0], right[1]])
    }
}

#[cfg(test)]
mod tests {
    use super::Resampler;
    use std::f32::consts::PI;

    fn convert(rate: u32, input: &[[f32; 2]], chunk: usize) -> Vec<i16> {
        let mut bytes = Vec::new();
        let mut resampler = Resampler::new(&mut bytes, rate).unwrap();
        for frames in input.chunks(chunk) {
            resampler.push(frames).unwrap();
        }
        resampler.finish().unwrap();
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect()
    }

    #[test]
    fn dc_is_preserved_at_edges_and_interior() {
        for rate in [7350, 44100, 48000, 96000] {
            let samples = convert(rate, &[[0.25, -0.5]; 300], 17);
            assert!(!samples.is_empty());
            for frame in samples.as_chunks::<2>().0 {
                assert!((frame[0] as i32 - 8192).abs() <= 1);
                assert!((frame[1] as i32 + 16384).abs() <= 1);
            }
        }
    }

    #[test]
    fn chunks_and_rounded_length_are_exact() {
        let input: Vec<_> = (0..1234)
            .map(|i| {
                let v = (i as f32 * 0.13).sin() * 0.7;
                [v, -v]
            })
            .collect();
        for rate in [7350, 32000, 44100, 48000, 88200, 96000] {
            let whole = convert(rate, &input, input.len());
            assert_eq!(whole, convert(rate, &input, 1));
            assert_eq!(whole, convert(rate, &input, 37));
            assert_eq!(
                whole.len() / 2,
                (input.len() as u64 * 48000 + u64::from(rate) / 2) as usize / rate as usize
            );
        }
        assert!(convert(44100, &[], 1).is_empty());
        for rate in [7350, 44100, 48000, 96000] {
            for len in [0, 1, 2, 31, 32, 33, 63, 69] {
                let input = vec![[0.1, -0.1]; len];
                let result = convert(rate, &input, 1);
                assert_eq!(
                    result.len() / 2,
                    (len * 48000 + rate as usize / 2) / rate as usize
                );
            }
        }
    }

    #[test]
    fn bypass_clips_and_rejects_unsupported_rates() {
        assert_eq!(
            convert(48000, &[[1.5, -1.5], [0.5, -0.5]], 1),
            [32767, -32768, 16384, -16384]
        );
        assert!(Resampler::new(Vec::new(), 0).is_err());
        assert!(Resampler::new(Vec::new(), 96001).is_err());
    }

    #[test]
    fn buffered_input_stays_bounded() {
        let mut resampler = Resampler::new(Vec::new(), 44100).unwrap();
        for _ in 0..10000 {
            resampler.push(&[[0.0, 0.0]]).unwrap();
            assert!(resampler.window.len() <= 65);
        }
    }

    #[test]
    fn downsampling_suppresses_above_nyquist() {
        let tone = |hz: f32| -> Vec<[f32; 2]> {
            (0..9600)
                .map(|i| {
                    let v = (2.0 * PI * hz * i as f32 / 96000.0).sin() * 0.8;
                    [v, v]
                })
                .collect()
        };
        let rms = |samples: Vec<i16>| {
            let values = &samples[200..samples.len() - 200];
            (values.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / values.len() as f64).sqrt()
        };
        let pass = rms(convert(96000, &tone(1000.0), 113));
        let stop = rms(convert(96000, &tone(30000.0), 113));
        assert!(pass > 16000.0);
        assert!(stop < pass * 0.02, "pass={pass} stop={stop}");
    }
}
