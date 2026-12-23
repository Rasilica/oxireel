//! `oxireel decode` tests require `ffmpeg` on PATH with the libx264 encoder; `oxireel` itself is run with an empty PATH.
use std::{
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
                "oxireel-decode-{}-{}",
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

fn ffmpeg(args: &[&str]) {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y"])
        .args(args)
        .output()
        .expect("ffmpeg is required on PATH, with the libx264 encoder");
    assert!(
        out.status.success(),
        "ffmpeg failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// 128x96 yuv420p H.264 from `testsrc2`; `x264` holds the encoder-specific options.
fn encode(path: &Path, frames: &str, x264: &[&str]) {
    let path = path.to_str().unwrap();
    let mut args = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=128x96:rate=25",
        "-frames:v",
        frames,
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
    ];
    args.extend_from_slice(x264);
    args.push(path);
    ffmpeg(&args);
}

fn encode_b_frames(path: &Path) {
    // Three B-frames and closed 10-frame GOPs: 35 frames span four GOPs.
    encode(
        path,
        "35",
        &[
            "-bf",
            "3",
            "-g",
            "10",
            "-x264-params",
            "keyint=10:min-keyint=10:scenecut=0:b-adapt=0",
        ],
    );
}

fn encode_baseline(path: &Path) {
    encode(path, "20", &["-profile:v", "baseline", "-bf", "0"]);
}

/// Complete raw yuv420p frames as ffmpeg decodes them.
fn reference(input: &Path) -> Vec<u8> {
    let dir = Dir::new();
    let raw = dir.path("reference.yuv");
    ffmpeg(&[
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

fn oxireel(input: &Path, output: &Path, track: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oxireel"))
        .arg("decode")
        .arg(input)
        .arg(output)
        .arg(track)
        .env("PATH", "")
        .output()
        .unwrap()
}

fn assert_failed(out: &Output) {
    assert!(!out.status.success(), "unexpected success: {out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(!out.stderr.is_empty(), "{out:?}");
}

fn assert_matches_ffmpeg(encode: fn(&Path)) {
    let dir = Dir::new();
    let (input, output) = (dir.path("in.mp4"), dir.path("out.yuv"));
    encode(&input);
    let expected = reference(&input);
    const FRAME: usize = 128 * 96 * 3 / 2;
    assert!(!expected.is_empty() && expected.len().is_multiple_of(FRAME));

    let out = oxireel(&input, &output, "0");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty(), "{out:?}");
    let actual = fs::read(&output).unwrap();
    assert_eq!(actual.len(), expected.len(), "frame count differs");
    assert!(actual == expected, "decoded bytes differ from ffmpeg");
}

#[test]
#[ignore = "requires FFmpeg"]
fn b_frame_multi_gop_matches_ffmpeg_byte_for_byte() {
    assert_matches_ffmpeg(encode_b_frames);
}

#[test]
#[ignore = "requires FFmpeg"]
fn multiple_slices_match_ffmpeg() {
    assert_matches_ffmpeg(|p| encode(p, "12", &["-x264-params", "slices=3", "-threads", "1"]));
}
#[test]
#[ignore = "requires FFmpeg"]
fn baseline_without_b_frames_matches_ffmpeg_byte_for_byte() {
    assert_matches_ffmpeg(encode_baseline);
}

#[test]
#[ignore = "requires FFmpeg"]
fn rejects_a_track_that_does_not_exist_without_creating_output() {
    let dir = Dir::new();
    let (input, output) = (dir.path("in.mp4"), dir.path("out.yuv"));
    encode_baseline(&input);
    for track in ["1", "4294967295"] {
        assert_failed(&oxireel(&input, &output, track));
        assert_eq!(dir.names(), ["in.mp4"], "track {track}");
    }
}

#[test]
#[ignore = "requires FFmpeg"]
fn rejects_non_decimal_track_as_usage() {
    let dir = Dir::new();
    let (input, output) = (dir.path("in.mp4"), dir.path("out.yuv"));
    encode_baseline(&input);
    for track in ["", "+0", "-1", "0.0", "4294967296"] {
        let out = oxireel(&input, &output, track);
        assert_failed(&out);
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("usage"),
            "{track:?}: {out:?}"
        );
        assert_eq!(dir.names(), ["in.mp4"], "track {track:?}");
    }
}

#[test]
#[ignore = "requires FFmpeg"]
fn never_overwrites_an_existing_output() {
    let dir = Dir::new();
    let (input, output) = (dir.path("in.mp4"), dir.path("out.yuv"));
    encode_baseline(&input);
    fs::write(&output, b"keep me").unwrap();
    assert_failed(&oxireel(&input, &output, "0"));
    assert_eq!(fs::read(&output).unwrap(), b"keep me");
}

#[test]
#[ignore = "requires FFmpeg"]
fn truncated_input_fails_and_removes_the_partial_output() {
    let dir = Dir::new();
    let (input, output) = (dir.path("in.mp4"), dir.path("out.yuv"));
    encode_b_frames(&input);
    let bytes = fs::read(&input).unwrap();
    fs::write(&input, &bytes[..bytes.len() / 2]).unwrap();
    assert_failed(&oxireel(&input, &output, "0"));
    assert_eq!(dir.names(), ["in.mp4"]);
}

fn convert(input: &Path, output: &Path, options: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oxireel"))
        .arg("convert")
        .arg(input)
        .arg(output)
        .args(options)
        .env("PATH", "")
        .output()
        .unwrap()
}

fn audio_hashes(input: &Path) -> Vec<u8> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(input)
        .args(["-map", "0:a", "-c", "copy", "-f", "framehash", "-"])
        .output()
        .unwrap();
    assert!(out.status.success());
    out.stdout
}

fn edit(input: &Path, output: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oxireel"))
        .arg("edit")
        .arg(input)
        .arg(output)
        .args(args)
        .env("PATH", "")
        .output()
        .unwrap()
}

fn pcm(input: &Path) -> Vec<i16> {
    let data = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(input)
        .args(["-map", "0:a", "-f", "s16le", "-"])
        .output()
        .unwrap();
    assert!(data.status.success());
    data.stdout
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(i16::from_le_bytes)
        .collect()
}

#[test]
#[ignore = "requires FFmpeg"]
fn edit_range_flip_scale_and_audio() {
    let dir = Dir::new();
    let input = dir.path("in.mp4");
    let output = dir.path("out.mp4");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=128x96:rate=25:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=443:sample_rate=48000:duration=2",
        "-c:a",
        "aac",
        "-c:v",
        "libx264",
        input.to_str().unwrap(),
    ]);
    let result = edit(
        &input,
        &output,
        &["400", "1200", "64", "48", "hflip", "gray"],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let frames = reference(&output);
    let src = reference(&input);
    assert_eq!(frames.len(), 20 * 64 * 48 * 3 / 2);
    for (i, f) in frames
        .as_chunks::<{ 64 * 48 * 3 / 2 }>()
        .0
        .iter()
        .enumerate()
    {
        assert!(f[64 * 48..].iter().all(|&c| c == 128));
        let y = &src[(10 + i) * 128 * 96 * 3 / 2..];
        let err: usize = f[..64 * 48]
            .iter()
            .enumerate()
            .map(|(j, v)| usize::from(v.abs_diff(y[j / 64 * 256 + (63 - j % 64) * 2])))
            .sum();
        assert!(err < 8 * 64 * 48, "luma error {err}");
    }
    let orig = pcm(&input);
    let cut = pcm(&output);
    assert!((38400..39424).contains(&cut.len()), "samples {}", cut.len());
    let error: i64 = cut[1024..38400]
        .iter()
        .zip(&orig[19200 + 1024..])
        .map(|(x, y)| i64::from(x.abs_diff(*y)))
        .sum();
    assert!(error < 10 * 37376, "audio error {error}");
}

#[test]
#[ignore = "requires FFmpeg"]
fn edit_fractional_rates() {
    for n in [24000, 30000, 60000] {
        let dir = Dir::new();
        let input = dir.path("in.mp4");
        let output = dir.path("out.mp4");
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size=128x96:rate={n}/1001:duration=1"),
            "-c:v",
            "libx264",
            input.to_str().unwrap(),
        ]);
        let result = convert(&input, &output, &[]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let data = fs::read(output).unwrap();
        let at = |tag: &[u8]| data.windows(4).position(|w| w == tag).unwrap();
        assert_eq!(
            &data[at(b"mdhd") + 16..at(b"mdhd") + 20],
            &(n as u32).to_be_bytes()
        );
        assert_eq!(
            &data[at(b"stts") + 16..at(b"stts") + 20],
            &1001u32.to_be_bytes()
        );
        let cut = dir.path("cut.mp4");
        assert!(
            edit(&input, &cut, &["0", "1000", "64", "48"])
                .status
                .success()
        );
        assert_eq!(reference(&cut).len(), n / 1000 * 64 * 48 * 3 / 2);
    }
}

#[test]
#[ignore = "requires FFmpeg"]
fn edit_rejects_invalid_ranges_and_options() {
    let dir = Dir::new();
    let input = dir.path("in.mp4");
    let output = dir.path("out.mp4");
    encode_baseline(&input);
    for args in [
        &["1", "2", "64", "48"][..],
        &["0", "900", "64", "48"],
        &["50", "10", "64", "48"],
        &["0", "100", "65", "48"],
        &["0", "100", "64", "48", "hflip", "hflip"],
        &["0", "100", "64", "48", "unknown"],
    ] {
        assert_failed(&edit(&input, &output, args));
        assert!(!output.exists());
    }
}

#[test]
#[ignore = "requires FFmpeg"]
fn advanced_edit_geometry_and_color() {
    let dir = Dir::new();
    let input = dir.path("in.mp4");
    encode_baseline(&input);
    let src = reference(&input);
    for mode in ["bilinear", "bicubic"] {
        let output = dir.path(&format!("{mode}.mp4"));
        let result = edit(
            &input,
            &output,
            &[
                "0",
                "80",
                "48",
                "64",
                "crop=16,8,64,48",
                "rotate=90",
                "brightness=10",
                "contrast=80",
                "saturation=0",
                mode,
                "threads=2",
            ],
        );
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let frames = reference(&output);
        assert_eq!(frames.len(), 2 * 48 * 64 * 3 / 2);
        let err: usize = frames[..48 * 64]
            .iter()
            .enumerate()
            .map(|(i, y)| {
                let v = i32::from(src[(8 + 47 - i % 48) * 128 + 16 + i / 48]);
                (i32::from(*y) - ((v - 128) * 80 / 100 + 138)).unsigned_abs() as usize
            })
            .sum();
        assert!(err < 48 * 64 * 8, "luma error {err}");
        assert!(frames[48 * 64..48 * 64 * 3 / 2].iter().all(|&v| v == 128));
    }
}

#[test]
#[ignore = "requires FFmpeg"]
fn advanced_edit_rejects_bad_filters() {
    let dir = Dir::new();
    let input = dir.path("in.mp4");
    let output = dir.path("out.mp4");
    encode_baseline(&input);
    for filters in [
        &["crop=1,0,16,16"][..],
        &["crop=0,0,130,96"],
        &["rotate=45"],
        &["saturation=301"],
        &["brightness=-256"],
        &["contrast=400"],
        &["threads=9"],
        &["threads=0"],
        &["bilinear", "bicubic"],
        &["rotate=90", "rotate=180"],
    ] {
        let args = [&["0", "80", "32", "32"][..], filters].concat();
        assert_failed(&edit(&input, &output, &args));
        assert!(!output.exists());
    }
}

#[test]
#[ignore = "requires FFmpeg"]
fn concat_keeps_the_order_and_can_drop_the_sound() {
    let dir = Dir::new();
    let a = dir.path("a.mp4");
    let b = dir.path("b.mp4");
    let out = dir.path("out.mp4");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=black:s=64x48:r=25:d=0.4",
        "-f",
        "lavfi",
        "-i",
        "sine=duration=0.4",
        "-c:a",
        "aac",
        "-c:v",
        "libx264",
        a.to_str().unwrap(),
    ]);
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=white:s=64x48:r=25:d=0.2",
        "-c:v",
        "libx264",
        b.to_str().unwrap(),
    ]);
    let run = |opts: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_oxireel"))
            .arg("concat")
            .arg(&out)
            .arg(&a)
            .arg(&b)
            .arg(&a)
            .args(opts)
            .env("PATH", "")
            .output()
            .unwrap()
    };
    for bad in [&["mute", "mute"][..], &["mute", "bitrate=128"]] {
        assert_failed(&run(bad));
        assert!(!out.exists());
    }
    let result = run(&["mute"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let frames = reference(&out);
    let len = 64 * 48 * 3 / 2;
    assert_eq!(frames.len(), 25 * len);
    for (i, f) in frames.chunks_exact(len).enumerate() {
        assert_eq!(f[0] > 128, (10..15).contains(&i));
    }
    assert!(
        !fs::read(&out).unwrap().windows(4).any(|w| w == b"mp4a"),
        "sound was kept"
    );
    assert_failed(&run(&["mute"]));
}

#[test]
#[ignore = "requires FFmpeg"]
fn convert_gray_preserves_audio_packets_and_timing() {
    let dir = Dir::new();
    let input = dir.path("av.mp4");
    let output = dir.path("gray.mp4");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=128x96:rate=25:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=sample_rate=48000:duration=2",
        "-map",
        "1:a",
        "-map",
        "0:v",
        "-c:a",
        "aac",
        "-c:v",
        "libx264",
        "-bf",
        "3",
        input.to_str().unwrap(),
    ]);
    let result = convert(&input, &output, &["gray"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        audio_hashes(&input) == audio_hashes(&output),
        "AAC packet or timing mismatch"
    );
    let frames = reference(&output);
    let pixels = 128 * 96;
    assert_eq!(frames.len(), 50 * pixels * 3 / 2);
    let original = reference(&input);
    assert_eq!(original.len(), frames.len());
    for (frame, source) in frames
        .chunks_exact(pixels * 3 / 2)
        .zip(original.chunks_exact(pixels * 3 / 2))
    {
        let error: usize = frame[..pixels]
            .iter()
            .zip(source)
            .map(|(a, b)| usize::from(a.abs_diff(*b)))
            .sum();
        assert!(error < 8 * pixels, "mean luma error exceeds 8");
        assert!(frame[pixels..].iter().all(|&c| c == 128));
        assert!(frame[..pixels].iter().any(|&y| y > 150));
    }
    assert_eq!(dir.names(), ["av.mp4", "gray.mp4"]);
}

#[test]
#[ignore = "requires FFmpeg"]
fn convert_color_video_only_and_output_safety() {
    let dir = Dir::new();
    let input = dir.path("in.mp4");
    let output = dir.path("out.mp4");
    encode_b_frames(&input);
    assert_failed(&convert(&input, &output, &["unknown"]));
    assert!(!output.exists());
    let result = convert(&input, &output, &[]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let frames = reference(&output);
    assert_eq!(frames.len(), 35 * 128 * 96 * 3 / 2);
    assert!(frames[128 * 96..128 * 96 * 3 / 2].iter().any(|&v| v != 128));
    let original = fs::read(&output).unwrap();
    assert_failed(&convert(&input, &output, &["gray"]));
    assert_eq!(fs::read(&output).unwrap(), original);
}

#[test]
#[ignore = "requires FFmpeg"]
fn edit_rejects_mismatched_audio_duration() {
    let dir = Dir::new();
    let input = dir.path("in.mp4");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=128x96:rate=25:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=duration=1",
        "-c:a",
        "aac",
        "-c:v",
        "libx264",
        input.to_str().unwrap(),
    ]);
    let output = dir.path("out.mp4");
    assert_failed(&edit(&input, &output, &["0", "1000", "64", "48"]));
    assert_eq!(dir.names(), ["in.mp4"]);
}

#[test]
fn missing_input_fails_without_creating_output() {
    let dir = Dir::new();
    let output = dir.path("out.yuv");
    assert_failed(&oxireel(&dir.path("missing.mp4"), &output, "0"));
    assert!(dir.names().is_empty());
}
