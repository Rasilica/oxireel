//! `oxireel encode` tests require `ffmpeg` on PATH as the reference decoder; `oxireel` itself is run with an empty PATH.
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

const WIDTH: usize = 66;
const HEIGHT: usize = 50;
const FPS: &str = "5";
const FRAMES: usize = 12;
const FRAME_LEN: usize = WIDTH * HEIGHT + 2 * (WIDTH / 2) * (HEIGHT / 2);
/// Lossy H.264 of smooth content must stay well above this luma PSNR.
const MIN_PSNR_DB: f64 = 25.0;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Dir(PathBuf);
impl Dir {
    fn new() -> Self {
        loop {
            let path = std::env::temp_dir().join(format!(
                "oxireel-encode-{}-{}",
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
    fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Deterministic smooth yuv420p: a gradient that drifts per frame plus a moving block.
fn yuv(width: usize, height: usize, frames: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(frames * (width * height * 3 / 2));
    for f in 0..frames {
        for y in 0..height {
            for x in 0..width {
                let in_block = (x + 2 * f) % width < 12 && (y + f) % height < 12;
                let base = 16 + (x + y + 3 * f) % 160;
                out.push(if in_block { 235 } else { base as u8 });
            }
        }
        for plane in 0..2 {
            for y in 0..height / 2 {
                for x in 0..width / 2 {
                    out.push((64 + plane * 80 + x + y + f) as u8);
                }
            }
        }
    }
    out
}

fn ffmpeg_output(args: &[&str]) -> Output {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-y"])
        .args(args)
        .output()
        .expect("ffmpeg is required on PATH");
    assert!(
        out.status.success(),
        "ffmpeg failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

/// Complete raw yuv420p frames as ffmpeg decodes them.
fn reference(input: &Path) -> Vec<u8> {
    let dir = Dir::new();
    let raw = dir.path("reference.yuv");
    ffmpeg_output(&[
        "-v",
        "error",
        "-i",
        input.to_str().unwrap(),
        "-map",
        "0:v:0",
        "-fps_mode",
        "passthrough",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "yuv420p",
        raw.to_str().unwrap(),
    ]);
    fs::read(raw).unwrap()
}

fn keyframes(input: &Path) -> usize {
    let out = ffmpeg_output(&[
        "-v",
        "info",
        "-i",
        input.to_str().unwrap(),
        "-map",
        "0:v:0",
        "-vf",
        "showinfo",
        "-f",
        "null",
        "-",
    ]);
    String::from_utf8_lossy(&out.stderr)
        .matches("iskey:1")
        .count()
}

fn oxireel(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oxireel"))
        .args(args)
        .env("PATH", "")
        .output()
        .unwrap()
}

fn encode(input: &Path, output: &Path, width: &str, height: &str, fps: &str) -> Output {
    oxireel(&[
        "encode",
        input.to_str().unwrap(),
        output.to_str().unwrap(),
        width,
        height,
        fps,
    ])
}

fn encode_default(input: &Path, output: &Path) -> Output {
    encode(input, output, "66", "50", FPS)
}

fn assert_ok(out: &Output) {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn assert_failed(out: &Output) {
    assert!(!out.status.success(), "unexpected success: {out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(!out.stderr.is_empty(), "{out:?}");
}

fn assert_usage(out: &Output) {
    assert_failed(out);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("usage"),
        "{out:?}"
    );
}

fn luma_psnr(original: &[u8], decoded: &[u8]) -> f64 {
    let (mut squared, mut count) = (0f64, 0f64);
    for (a, b) in original.chunks(FRAME_LEN).zip(decoded.chunks(FRAME_LEN)) {
        for (x, y) in a[..WIDTH * HEIGHT].iter().zip(&b[..WIDTH * HEIGHT]) {
            let d = f64::from(*x) - f64::from(*y);
            squared += d * d;
            count += 1.0;
        }
    }
    if squared == 0.0 {
        return f64::INFINITY;
    }
    10.0 * (255.0 * 255.0 * count / squared).log10()
}

fn setup() -> (Dir, PathBuf, PathBuf, Vec<u8>) {
    let dir = Dir::new();
    let (input, output) = (dir.path("in.yuv"), dir.path("out.mp4"));
    let data = yuv(WIDTH, HEIGHT, FRAMES);
    assert_eq!(data.len(), FRAMES * FRAME_LEN);
    fs::write(&input, &data).unwrap();
    (dir, input, output, data)
}

#[test]
#[ignore = "requires FFmpeg"]
fn encodes_probeable_mp4_that_decodes_like_ffmpeg_with_quality() {
    let (dir, input, output, data) = setup();
    let out = encode_default(&input, &output);
    assert_ok(&out);
    assert!(out.stdout.is_empty(), "{out:?}");
    assert_eq!(dir.names(), ["in.yuv", "out.mp4"]);

    let probe = oxireel(&["probe", output.to_str().unwrap()]);
    assert_ok(&probe);
    assert_eq!(
        String::from_utf8(probe.stdout).unwrap(),
        "{\"format\":\"mp4\",\"duration_ms\":2400,\"tracks\":[{\"kind\":\"video\",\"codec\":\"avc1\",\"width\":66,\"height\":50}]}\n"
    );
    assert!(keyframes(&output) >= 2, "expected at least two GOPs");

    let expected = reference(&output);
    assert_eq!(expected.len(), data.len(), "frame count differs");
    let decoded = dir.path("decoded.yuv");
    assert_ok(&oxireel(&[
        "decode",
        output.to_str().unwrap(),
        decoded.to_str().unwrap(),
        "0",
    ]));
    assert!(
        fs::read(&decoded).unwrap() == expected,
        "oxireel decode differs from ffmpeg"
    );

    let psnr = luma_psnr(&data, &expected);
    assert!(psnr >= MIN_PSNR_DB, "luma PSNR {psnr:.1} dB");
}

#[test]
#[ignore = "requires FFmpeg"]
fn accepts_boundary_dimensions_and_fps() {
    for (fps, frames) in [("1", 2), ("120", 3)] {
        let dir = Dir::new();
        let (input, output) = (dir.path("in.yuv"), dir.path("out.mp4"));
        let frame_len = 16 * 16 * 3 / 2;
        fs::write(&input, vec![128u8; frames * frame_len]).unwrap();
        assert_ok(&encode(&input, &output, "16", "16", fps));
        assert_eq!(reference(&output).len(), frames * frame_len, "fps {fps}");
    }
}

#[test]
fn rejects_invalid_dimensions_without_creating_output() {
    let (dir, input, output, _) = setup();
    for (width, height) in [
        ("15", "50"),
        ("66", "15"),
        ("0", "0"),
        ("67", "50"),
        ("66", "51"),
        ("4097", "50"),
        ("4098", "50"),
        ("66", "4098"),
    ] {
        assert_failed(&encode(&input, &output, width, height, FPS));
        assert_eq!(dir.names(), ["in.yuv"], "{width}x{height}");
    }
}

#[test]
fn rejects_fps_outside_range_without_creating_output() {
    let (dir, input, output, _) = setup();
    for fps in ["0", "121", "4294967295"] {
        assert_failed(&encode(&input, &output, "66", "50", fps));
        assert_eq!(dir.names(), ["in.yuv"], "fps {fps}");
    }
}

#[test]
fn rejects_non_decimal_numbers_and_wrong_arity_as_usage() {
    let (dir, input, output, _) = setup();
    for (width, height, fps) in [
        ("", "50", "5"),
        ("+66", "50", "5"),
        ("66", "-50", "5"),
        ("66", "50", "5.0"),
        ("66", "50", "4294967296"),
    ] {
        assert_usage(&encode(&input, &output, width, height, fps));
    }
    let (i, o) = (input.to_str().unwrap(), output.to_str().unwrap());
    for args in [
        &["encode", i, o, "66", "50"][..],
        &["encode", i, o, "66", "50", "5", "extra"],
    ] {
        assert_usage(&oxireel(args));
    }
    assert_eq!(dir.names(), ["in.yuv"]);
}

#[test]
fn never_overwrites_an_existing_output() {
    let (_dir, input, output, _) = setup();
    fs::write(&output, b"keep me").unwrap();
    assert_failed(&encode_default(&input, &output));
    assert_eq!(fs::read(&output).unwrap(), b"keep me");
}

#[test]
fn missing_input_fails_without_creating_output() {
    let dir = Dir::new();
    assert_failed(&encode_default(
        &dir.path("missing.yuv"),
        &dir.path("out.mp4"),
    ));
    assert!(dir.names().is_empty());
}

#[test]
fn empty_or_partial_frame_input_fails_and_leaves_no_output() {
    let (dir, input, output, data) = setup();
    for len in [0, data.len() - 1, FRAME_LEN / 2] {
        fs::write(&input, &data[..len]).unwrap();
        assert_failed(&encode_default(&input, &output));
        assert_eq!(dir.names(), ["in.yuv"], "input length {len}");
    }
}
