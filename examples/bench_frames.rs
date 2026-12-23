//! Times `ff::frames::invert` on a deterministic 24-bit frame.
//!
//! cargo run --release --example bench_frames -- WIDTH HEIGHT ITERATIONS [--gpu]

use std::hint::black_box;
use std::io;
use std::process::ExitCode;
use std::time::{Duration, Instant};

const USAGE: &str = "usage: bench_frames WIDTH HEIGHT ITERATIONS [--gpu]
  WIDTH, HEIGHT: 1..=8192, at most 16777216 pixels; ITERATIONS: 1..=1000";
const MAX_SIDE: usize = 8192;
const MAX_PIXELS: usize = 1 << 24;
const MAX_ITERATIONS: usize = 1000;
const BYTES_PER_PIXEL: usize = 3;
const WARMUP_RUNS: usize = 3;

struct Config {
    width: usize,
    height: usize,
    iterations: usize,
    gpu: bool,
}

fn parse(mut args: impl Iterator<Item = String>) -> Option<Config> {
    let mut number = |max: usize| {
        let value: usize = args.next()?.parse().ok()?;
        (1..=max).contains(&value).then_some(value)
    };
    let width = number(MAX_SIDE)?;
    let height = number(MAX_SIDE)?;
    let iterations = number(MAX_ITERATIONS)?;
    let gpu = match args.next().as_deref() {
        None => false,
        Some("--gpu") => true,
        Some(_) => return None,
    };
    (args.next().is_none() && width * height <= MAX_PIXELS).then_some(Config {
        width,
        height,
        iterations,
        gpu,
    })
}

fn frame(length: usize) -> Vec<u8> {
    (0..length).map(|i| (i % 251) as u8).collect()
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort_unstable();
    let middle = times.len() / 2;
    if times.len().is_multiple_of(2) {
        (times[middle - 1] + times[middle]) / 2
    } else {
        times[middle]
    }
}

/// Median time of `invert` alone. Copying the input and checking every output byte
/// against the scalar result happen outside the timed region.
fn measure(
    source: &[u8],
    iterations: usize,
    mut invert: impl FnMut(&mut [u8]) -> io::Result<()>,
) -> io::Result<Duration> {
    let mut bytes = source.to_vec();
    let mut times = Vec::with_capacity(iterations);
    for run in 0..WARMUP_RUNS + iterations {
        bytes.copy_from_slice(source);
        let start = Instant::now();
        invert(black_box(&mut bytes))?;
        black_box(&bytes);
        let elapsed = start.elapsed();
        if let Some(at) = bytes
            .iter()
            .zip(source)
            .position(|(&got, &was)| got != !was)
        {
            return Err(io::Error::other(format!("wrong output at byte {at}")));
        }
        if run >= WARMUP_RUNS {
            times.push(elapsed);
        }
    }
    Ok(median(times))
}

fn bench(config: &Config) -> io::Result<()> {
    let pixels = config.width * config.height;
    let source = frame(pixels * BYTES_PER_PIXEL);
    println!(
        "{}x{}, {} iterations, {} bytes per frame",
        config.width,
        config.height,
        config.iterations,
        source.len()
    );
    let backends: &[(&str, bool)] = if config.gpu {
        &[("CPU", false), ("GPU", true)]
    } else {
        &[("CPU", false)]
    };
    for &(name, gpu) in backends {
        let time = measure(&source, config.iterations, |bytes| {
            ff::frames::invert(bytes, gpu)
        })
        .map_err(|error| io::Error::new(error.kind(), format!("{name}: {error}")))?;
        // A tiny frame can finish within one clock tick.
        let seconds = time.max(Duration::from_nanos(1)).as_secs_f64();
        println!(
            "{name}: median {:.3} ms, {:.1} MPix/s",
            time.as_secs_f64() * 1e3,
            pixels as f64 / seconds / 1e6
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    let Some(config) = parse(std::env::args().skip(1)) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match bench(&config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("bench_frames: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Option<Config> {
        parse(list.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn parses_dimensions_iterations_and_gpu_flag() {
        let config = args(&["640", "480", "5", "--gpu"]).unwrap();
        assert_eq!((config.width, config.height), (640, 480));
        assert_eq!((config.iterations, config.gpu), (5, true));
        assert!(!args(&["1", "1", "1"]).unwrap().gpu);
    }

    #[test]
    fn rejects_bad_or_unbounded_arguments() {
        for list in [
            &["640", "480"][..],
            &["0", "480", "5"],
            &["640", "480", "0"],
            &["640", "480", "1001"],
            &["8193", "1", "1"],
            &["8192", "8192", "1"],
            &["640", "480", "5", "--cpu"],
            &["640", "480", "5", "--gpu", "x"],
        ] {
            assert!(args(list).is_none(), "{list:?}");
        }
    }

    #[test]
    fn median_handles_odd_and_even_counts() {
        let ms = Duration::from_millis;
        assert_eq!(median(vec![ms(9), ms(1), ms(5)]), ms(5));
        assert_eq!(median(vec![ms(8), ms(2), ms(4), ms(6)]), ms(5));
    }

    #[test]
    fn measure_rejects_a_wrong_output_byte() {
        let source = frame(17);
        let result = measure(&source, 1, |bytes| {
            bytes.iter_mut().for_each(|byte| *byte = !*byte);
            bytes[16] ^= 1;
            Ok(())
        });
        assert!(result.unwrap_err().to_string().contains("byte 16"));
    }
}
