//! Ignored integration tests: `oxireel decode-audio` runs with an empty PATH (no ffmpeg),
//! while fixtures and reference PCM come from ffmpeg (libx264 + AAC) found on the test PATH.
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

const RATE: usize = 48_000;
const ONE_SECOND_BYTES: usize = RATE * 2 * 2;
const MIN_CORRELATION: f64 = 0.98;
const MAX_RMS_ERROR: f64 = 0.05;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Dir(PathBuf);
impl Dir {
    fn new() -> Self {
        loop {
            let path = std::env::temp_dir().join(format!(
                "oxireel-native-audio-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create {}: {e}", path.display()),
            }
        }
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn checked(cmd: &mut Command) {
    let out = cmd.output().expect("run command");
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// 64x64 25fps single-slice H.264, 1 second, plus optional AAC-LC `(sample_rate, channels)` sine.
fn fixture(path: &Path, audio: Option<(u32, u32)>) {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=64x64:rate=25:duration=1");
    if let Some((rate, channels)) = audio {
        cmd.args(["-f", "lavfi", "-i"])
            .arg(format!("sine=frequency=1000:sample_rate={rate}:duration=1"))
            .args(["-c:a", "aac", "-profile:a", "aac_low"])
            .args(["-ar", &rate.to_string(), "-ac", &channels.to_string()]);
    }
    cmd.args(["-t", "1", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .args(["-x264-params", "slices=1", "-threads", "1"])
        .arg(path);
    checked(&mut cmd);
}

fn ffmpeg_reference(input: &Path, output: &Path) {
    checked(
        Command::new("ffmpeg")
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(input)
            .args(["-vn", "-ac", "2", "-ar", "48000", "-f", "s16le"])
            .arg(output),
    );
}

fn decode_audio(input: &Path, output: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oxireel"))
        .env("PATH", "")
        .arg("decode-audio")
        .arg(input)
        .arg(output)
        .output()
        .expect("run oxireel")
}

/// Interleaved s16le stereo bytes -> (left, right).
fn channels(bytes: &[u8]) -> (Vec<f64>, Vec<f64>) {
    let samples: Vec<f64> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| f64::from(i16::from_le_bytes([b[0], b[1]])))
        .collect();
    let left = samples.iter().step_by(2).copied().collect();
    let right = samples.iter().skip(1).step_by(2).copied().collect();
    (left, right)
}

fn rms(x: &[f64]) -> f64 {
    (x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64).sqrt()
}

fn correlation(a: &[f64], b: &[f64]) -> f64 {
    let dot: f64 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    dot / (a.iter().map(|v| v * v).sum::<f64>() * b.iter().map(|v| v * v).sum::<f64>()).sqrt()
}

fn assert_matches_ffmpeg(audio: (u32, u32)) {
    let dir = Dir::new();
    let (input, ours, reference) = (dir.path("in.mp4"), dir.path("a.pcm"), dir.path("r.pcm"));
    fixture(&input, Some(audio));
    ffmpeg_reference(&input, &reference);

    let out = decode_audio(&input, &ours);
    assert!(
        out.status.success(),
        "oxireel failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let (pcm, expected) = (fs::read(&ours).unwrap(), fs::read(&reference).unwrap());
    assert_eq!(pcm.len(), ONE_SECOND_BYTES);

    let ((left, right), (ref_left, _)) = (channels(&pcm), channels(&expected));
    let (got, want) = (rms(&left), rms(&ref_left[..RATE]));
    assert!(
        want > 1000.0,
        "reference sine is unexpectedly quiet: {want}"
    );
    assert!(
        ((got - want) / want).abs() < MAX_RMS_ERROR,
        "rms {got} vs {want}"
    );
    let corr = correlation(&left[12000..36000], &ref_left[12000..36000]);
    assert!(corr > MIN_CORRELATION, "correlation {corr}");
    if audio.1 == 1 {
        assert_eq!(left, right, "mono must be duplicated to both channels");
    }
}

#[test]
#[ignore = "requires ffmpeg with libx264 and AAC on PATH"]
fn decodes_48k_stereo_to_192000_bytes_matching_ffmpeg() {
    assert_matches_ffmpeg((48_000, 2));
}

#[test]
#[ignore = "requires ffmpeg with libx264 and AAC on PATH"]
fn resamples_44100_stereo_to_48k_matching_ffmpeg() {
    assert_matches_ffmpeg((44_100, 2));
}

#[test]
#[ignore = "requires ffmpeg with libx264 and AAC on PATH"]
fn upmixes_48k_mono_to_stereo_matching_ffmpeg() {
    assert_matches_ffmpeg((48_000, 1));
}

#[test]
#[ignore = "requires ffmpeg with libx264 and AAC on PATH"]
fn rejects_input_without_audio_and_leaves_no_output() {
    let dir = Dir::new();
    let (input, output) = (dir.path("video.mp4"), dir.path("a.pcm"));
    fixture(&input, None);

    let out = decode_audio(&input, &output);

    assert!(!out.status.success());
    assert!(!out.stderr.is_empty());
    assert!(!output.exists(), "partial output left behind");
}

#[test]
#[ignore = "requires ffmpeg with libx264 and AAC on PATH"]
fn refuses_to_overwrite_existing_output() {
    let dir = Dir::new();
    let (input, output) = (dir.path("in.mp4"), dir.path("a.pcm"));
    fixture(&input, Some((48_000, 2)));
    fs::write(&output, b"keep").unwrap();

    let out = decode_audio(&input, &output);

    assert!(!out.status.success());
    assert_eq!(fs::read(&output).unwrap(), b"keep");
}
