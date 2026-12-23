//! Ignored integration tests require ffmpeg with libx264 and AAC on PATH.
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Dir(PathBuf);
impl Dir {
    fn new() -> Self {
        loop {
            let path = std::env::temp_dir().join(format!(
                "oxireel-audio-{}-{}",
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

fn checked(cmd: &mut Command) -> Output {
    let out = cmd.output().expect("run command");
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn fixture(path: &Path, audio: bool) {
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-v",
        "error",
        "-nostdin",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=64x64:rate=25:duration=1",
    ]);
    if audio {
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=1000:sample_rate=48000:duration=1",
            "-c:a",
            "aac",
        ]);
    }
    cmd.args([
        "-t",
        "1",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-x264-params",
        "slices=1",
        "-threads",
        "1",
    ])
    .arg(path);
    checked(&mut cmd);
}

fn cli(args: &[&OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oxireel"))
        .env("PATH", "")
        .args(args)
        .output()
        .unwrap()
}
fn ok(out: &Output) {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
fn bad(out: &Output) {
    assert!(!out.status.success(), "unexpected success: {out:?}");
    assert!(!out.stderr.is_empty(), "missing diagnostic: {out:?}");
}
fn edit(input: &Path, output: &Path, options: &[&str]) -> Output {
    let mut args = vec![
        OsStr::new("audio-edit"),
        input.as_os_str(),
        output.as_os_str(),
    ];
    args.extend(options.iter().map(OsStr::new));
    cli(&args)
}
fn concat(output: &Path, inputs: &[&Path]) -> Output {
    let mut args = vec![OsStr::new("concat"), output.as_os_str()];
    args.extend(inputs.iter().map(|p| p.as_os_str()));
    cli(&args)
}

fn frames(path: &Path) -> usize {
    let bytes = checked(
        Command::new("ffmpeg")
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(path)
            .args([
                "-map", "0:v:0", "-pix_fmt", "yuv420p", "-f", "rawvideo", "-",
            ]),
    )
    .stdout;
    let size = 64 * 64 * 3 / 2;
    assert_eq!(bytes.len() % size, 0);
    bytes.len() / size
}
fn pcm(path: &Path) -> Vec<i16> {
    let bytes = checked(
        Command::new("ffmpeg")
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(path)
            .args([
                "-map", "0:a:0", "-ac", "2", "-ar", "48000", "-f", "s16le", "-",
            ]),
    )
    .stdout;
    // Compare the left channel after the same stereo conversion on both files.
    assert_eq!(bytes.len() % 4, 0);
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect()
}
fn rms(samples: &[i16], start_ms: usize, end_ms: usize) -> f64 {
    let range = &samples[start_ms * 48..end_ms * 48];
    (range.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / range.len() as f64).sqrt()
}

#[test]
#[ignore = "requires ffmpeg with libx264 and AAC"]
fn concat_audio_then_video_only_pads_silence() {
    let dir = Dir::new();
    let tone = dir.path("tone.mp4");
    let silent = dir.path("silent.mp4");
    let output = dir.path("joined.mp4");
    fixture(&tone, true);
    fixture(&silent, false);
    ok(&concat(&output, &[&tone, &silent]));
    assert_eq!(frames(&output), 50);
    let samples = pcm(&output);
    assert!(
        (96_000..97_024).contains(&samples.len()),
        "only {} samples",
        samples.len()
    );
    let audible = rms(&samples, 200, 800);
    let silence = rms(&samples, 1200, 1800);
    assert!(audible > 500.0, "tone RMS {audible}");
    assert!(
        silence < 10.0 && silence < audible * 0.02,
        "silence RMS {silence}, tone RMS {audible}"
    );
}

#[test]
#[ignore = "requires ffmpeg with libx264 and AAC"]
fn audio_edit_applies_gain_fades_and_mute() {
    let dir = Dir::new();
    let input = dir.path("tone.mp4");
    fixture(&input, true);
    let original = pcm(&input);
    let baseline = rms(&original, 300, 700);
    assert!(baseline > 500.0);
    for (name, options) in [
        ("gain", &["volume=200", "bitrate=128"][..]),
        ("max-gain", &["volume=400"][..]),
        ("zero", &["volume=0"][..]),
        ("fade", &["fade-in=400", "fade-out=400"][..]),
        ("mute", &["mute"][..]),
    ] {
        let output = dir.path(&format!("{name}.mp4"));
        ok(&edit(&input, &output, options));
        assert_eq!(frames(&output), 25);
        let samples = pcm(&output);
        assert!(samples.len() >= 46_000);
        let middle = rms(&samples, 450, 550);
        match name {
            "gain" => assert!(
                middle > baseline * 1.7 && middle < baseline * 2.3,
                "gain: {middle}, baseline: {baseline}"
            ),
            "max-gain" => assert!(
                middle > baseline * 3.4 && middle < baseline * 4.6,
                "gain: {middle}, baseline: {baseline}"
            ),
            "fade" => {
                let start = rms(&samples, 30, 130);
                let end = rms(&samples, 870, 970);
                assert!(middle > baseline * 0.75, "middle {middle}");
                assert!(
                    start < middle * 0.5 && end < middle * 0.5,
                    "start {start}, middle {middle}, end {end}"
                );
            }
            _ => {
                let all = (samples.iter().map(|&v| (v as f64).powi(2)).sum::<f64>()
                    / samples.len() as f64)
                    .sqrt();
                assert!(all < 10.0, "{name} RMS {all}");
            }
        }
    }
}

#[test]
#[ignore = "requires ffmpeg with libx264 and AAC"]
fn rejects_invalid_arguments_and_preserves_existing_output() {
    let dir = Dir::new();
    let input = dir.path("tone.mp4");
    let silent = dir.path("silent.mp4");
    let output = dir.path("out.mp4");
    fixture(&input, true);
    fixture(&silent, false);
    for option in [
        "volume=401",
        "volume=-1",
        "volume=no",
        "fade-in=-1",
        "fade-out=no",
        "unknown",
        "volume=100",
        "mute=1",
    ] {
        // A valid option followed by itself tests duplicate handling.
        let result = if option == "volume=100" {
            edit(&input, &output, &[option, option])
        } else {
            edit(&input, &output, &[option])
        };
        bad(&result);
        assert!(!output.exists(), "{option:?} left output");
    }
    bad(&edit(&input, &output, &["fade-in=501", "fade-out=500"]));
    bad(&edit(&silent, &output, &["mute"]));
    bad(&concat(&output, &[&input]));
    assert!(!output.exists());
    bad(&edit(&silent, &output, &["mute"]));
    assert!(!output.exists());
    fs::write(&output, b"keep me").unwrap();
    bad(&concat(&output, &[&input, &silent]));
    assert_eq!(fs::read(&output).unwrap(), b"keep me");
    bad(&edit(&input, &output, &["volume=200"]));
    assert_eq!(fs::read(&output).unwrap(), b"keep me");
    bad(&edit(&input, &output, &["volume=401"]));
    assert_eq!(fs::read(&output).unwrap(), b"keep me");
}
