//! End-to-end media tests require `ffmpeg` on PATH with libx264 and AAC encoders.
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
                "ff-media-{}-{}",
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
    fn entries(&self) -> Vec<PathBuf> {
        let mut paths: Vec<_> = fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        paths.sort();
        paths
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn checked(mut cmd: Command) -> Output {
    let out = cmd
        .output()
        .expect("ffmpeg is required on PATH, with libx264 and AAC encoders");
    assert!(
        out.status.success(),
        "command failed: {}",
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
        "testsrc2=size=320x180:rate=25:duration=2",
    ]);
    if audio {
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=1000:sample_rate=48000:duration=2",
            "-c:a",
            "aac",
        ]);
    }
    cmd.args(["-t", "2", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .arg(path);
    checked(cmd);
}

fn cli(args: &[&OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ff"))
        .args(args)
        .output()
        .unwrap()
}

fn run(op: &str, input: &Path, output: &Path, extra: &[&str]) -> Output {
    let mut args = vec![OsStr::new(op), input.as_os_str(), output.as_os_str()];
    args.extend(extra.iter().map(OsStr::new));
    cli(&args)
}

fn success(out: &Output) {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
fn failure(out: &Output) {
    assert!(!out.status.success(), "unexpected success: {out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(!out.stderr.is_empty(), "{out:?}");
}
fn probe(path: &Path) -> String {
    let out = cli(&[OsStr::new("probe"), path.as_os_str()]);
    success(&out);
    String::from_utf8(out.stdout).unwrap()
}

// Column six excludes any trailing side-data hashes.
// Compare each compressed packet's payload hash, independent of container timestamps.
fn packet_hashes(path: &Path, stream: &str) -> Vec<String> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin", "-i"]).arg(path).args([
        "-map",
        stream,
        "-c",
        "copy",
        "-f",
        "framehash",
        "-hash",
        "sha256",
        "-",
    ]);
    let out = checked(cmd);
    let text = String::from_utf8(out.stdout).unwrap();
    text.lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(|line| line.split(',').nth(5).unwrap().trim().to_owned())
        .collect()
}

fn frames(path: &Path) -> Vec<u8> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin", "-i"]).arg(path).args([
        "-map", "0:v:0", "-pix_fmt", "yuv444p", "-f", "rawvideo", "-",
    ]);
    checked(cmd).stdout
}

fn rgb_frames(path: &Path) -> Vec<u8> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"]);
    checked(cmd).stdout
}

// Feed the extracted bytes to FFmpeg as one raw frame to hash them unchanged.
fn raw_hash(path: &Path) -> String {
    let size = fs::metadata(path).unwrap().len();
    assert!(size > 0);
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-v",
        "error",
        "-nostdin",
        "-f",
        "rawvideo",
        "-pixel_format",
        "gray",
    ])
    .args(["-video_size", &format!("{size}x1"), "-i"])
    .arg(path)
    .args(["-c", "copy", "-f", "framehash", "-hash", "sha256", "-"]);
    let out = checked(cmd);
    let text = String::from_utf8(out.stdout).unwrap();
    text.lines()
        .find(|line| !line.starts_with('#') && !line.trim().is_empty())
        .unwrap()
        .split(',')
        .nth(5)
        .unwrap()
        .trim()
        .to_owned()
}

#[test]
fn extract_samples_match_packet_hashes_and_fail_cleanly() {
    let dir = Dir::new();
    let input = dir.path("input.mp4");
    let output = dir.path("sample.bin");
    fixture(&input, true);
    for (track, stream) in [("0", "0:v:0"), ("1", "0:a:0")] {
        let hashes = packet_hashes(&input, stream);
        assert!(hashes.len() > 10);
        for index in [0, 10] {
            success(&run(
                "extract",
                &input,
                &output,
                &[track, &index.to_string()],
            ));
            assert_eq!(
                raw_hash(&output),
                hashes[index],
                "track {track}, sample {index}"
            );
            fs::remove_file(&output).unwrap();
        }
    }
    let before = dir.entries();
    for args in [["2", "0"], ["0", "4294967295"], ["-1", "0"], ["0", "+1"]] {
        failure(&run("extract", &input, &output, &args));
        assert_eq!(dir.entries(), before, "{args:?}");
    }
    fs::write(&output, b"keep me").unwrap();
    failure(&run("extract", &input, &output, &["0", "0"]));
    failure(&run("extract", &input, &output, &["0", "4294967295"]));
    assert_eq!(fs::read(&output).unwrap(), b"keep me");
}

#[test]
fn hflip_mirrors_video_pixels() {
    let dir = Dir::new();
    let input = dir.path("input.mp4");
    let output = dir.path("flipped.mp4");
    fixture(&input, true);
    success(&run("hflip", &input, &output, &[]));
    let before = rgb_frames(&input);
    let after = rgb_frames(&output);
    let frame_size = 320 * 180 * 3;
    assert_eq!(before.len(), 50 * frame_size);
    assert_eq!(after.len(), before.len());
    for (index, (original, flipped)) in before
        .chunks_exact(frame_size)
        .zip(after.chunks_exact(frame_size))
        .enumerate()
    {
        let error: u64 = original
            .as_chunks::<960>()
            .0
            .iter()
            .zip(flipped.as_chunks::<960>().0)
            .map(|(a, b)| {
                a.as_chunks::<3>()
                    .0
                    .iter()
                    .rev()
                    .flatten()
                    .zip(b)
                    .map(|(&x, &y)| u64::from(x.abs_diff(y)))
                    .sum::<u64>()
            })
            .sum();
        assert!(
            error < 20 * frame_size as u64,
            "frame {index} mean error {}",
            error as f64 / frame_size as f64
        );
    }
    assert!(probe(&output).contains("\"kind\":\"audio\""));
    assert_eq!(dir.entries().len(), 2);
}

fn top_level_atoms(path: &Path) -> Vec<[u8; 4]> {
    let bytes = fs::read(path).unwrap();
    let mut atoms = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        assert!(bytes.len() - pos >= 8, "truncated atom header");
        let short = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap());
        let size = match short {
            0 => bytes.len() - pos,
            1 => {
                assert!(bytes.len() - pos >= 16);
                usize::try_from(u64::from_be_bytes(
                    bytes[pos + 8..pos + 16].try_into().unwrap(),
                ))
                .unwrap()
            }
            n => n as usize,
        };
        assert!(size >= (if short == 1 { 16 } else { 8 }) && size <= bytes.len() - pos);
        atoms.push(bytes[pos + 4..pos + 8].try_into().unwrap());
        pos += size;
    }
    atoms
}

fn atom_before(path: &Path, first: &[u8; 4], second: &[u8; 4]) -> bool {
    let atoms = top_level_atoms(path);
    atoms.iter().position(|atom| atom == first).unwrap()
        < atoms.iter().position(|atom| atom == second).unwrap()
}

#[test]
fn probe_remux_and_transcode() {
    let dir = Dir::new();
    let input = dir.path("input.mp4");
    fixture(&input, true);
    let json = probe(&input);
    assert_eq!(
        json,
        "{\"format\":\"mp4\",\"duration_ms\":2000,\"tracks\":[{\"kind\":\"video\",\"codec\":\"avc1\",\"width\":320,\"height\":180},{\"kind\":\"audio\",\"codec\":\"mp4a\"}]}\n"
    );

    let remux = dir.path("remux.mp4");
    success(&run("remux", &input, &remux, &[]));
    for stream in ["0:v:0", "0:a:0"] {
        let before = packet_hashes(&input, stream);
        assert!(!before.is_empty());
        assert_eq!(before, packet_hashes(&remux, stream), "{stream}");
    }
    let remuxed = probe(&remux);
    assert!(remuxed.contains("\"codec\":\"avc1\",\"width\":320,\"height\":180"));
    assert!(remuxed.contains("\"kind\":\"audio\",\"codec\":\"mp4a\""));

    let remux_ffmpeg = dir.path("remux-ffmpeg.mp4");
    success(&run("remux-ffmpeg", &input, &remux_ffmpeg, &[]));
    for stream in ["0:v:0", "0:a:0"] {
        assert_eq!(
            packet_hashes(&input, stream),
            packet_hashes(&remux_ffmpeg, stream)
        );
    }

    let transcode = dir.path("transcode.mp4");
    success(&run("transcode", &input, &transcode, &[]));
    let transcoded = probe(&transcode);
    assert!(transcoded.contains("\"duration_ms\":2000"));
    assert!(transcoded.contains("\"kind\":\"video\""));
    assert!(transcoded.contains("\"kind\":\"audio\""));
    assert!(transcoded.contains("\"width\":320,\"height\":180"));
    assert_eq!(frames(&transcode).len(), 50 * 320 * 180 * 3);
    assert_eq!(dir.entries().len(), 4, "staging files remain");
}

#[test]
fn edit_trims_scales_and_grayscales() {
    let dir = Dir::new();
    let input = dir.path("input.mp4");
    let output = dir.path("edit.mp4");
    fixture(&input, true);
    success(&run("edit", &input, &output, &["400", "1400", "160", "90"]));
    let json = probe(&output);
    assert!(json.contains("\"width\":160,\"height\":90"), "{json}");
    assert!(json.contains("\"kind\":\"audio\""), "{json}");
    let decoded = frames(&output);
    let plane = 160 * 90;
    assert_eq!(decoded.len(), 25 * plane * 3);
    for frame in decoded.chunks_exact(plane * 3) {
        assert!(
            frame[plane..].iter().all(|v| (126..=130).contains(v)),
            "non-gray chroma"
        );
    }
    assert_eq!(dir.entries().len(), 2, "staging files remain");
}

#[test]
fn video_without_audio_is_supported() {
    let dir = Dir::new();
    let input = dir.path("silent.mp4");
    fixture(&input, false);
    assert!(!probe(&input).contains("\"kind\":\"audio\""));
    let mut expected = vec![input.clone()];
    for (op, extra) in [
        ("remux", &[][..]),
        ("remux-ffmpeg", &[][..]),
        ("invert-video", &["25"][..]),
        ("transcode", &[][..]),
        ("hflip", &[][..]),
        ("edit", &["400", "1400", "160", "90"][..]),
    ] {
        let output = dir.path(&format!("{op}.mp4"));
        success(&run(op, &input, &output, extra));
        let json = probe(&output);
        assert!(json.contains("\"kind\":\"video\""), "{json}");
        assert!(!json.contains("\"kind\":\"audio\""), "{json}");
        assert!(!frames(&output).is_empty());
        expected.push(output);
    }
    expected.sort();
    assert_eq!(dir.entries(), expected, "staging files remain");
}

#[test]
fn rejects_invalid_edits_without_leaving_files() {
    let dir = Dir::new();
    let input = dir.path("input.mp4");
    let output = dir.path("out.mp4");
    fixture(&input, true);
    let before = dir.entries();
    for args in [
        ["400", "400", "160", "90"],
        ["1400", "400", "160", "90"],
        ["0", "2001", "160", "90"],
        ["0", "1000", "0", "90"],
        ["0", "1000", "160", "0"],
        ["-1", "1000", "160", "90"],
        ["0", "1000", "4294967296", "90"],
    ] {
        failure(&run("edit", &input, &output, &args));
        assert_eq!(dir.entries(), before, "{args:?}");
    }
}

#[test]
fn rejects_existing_destinations_and_corrupt_input() {
    let dir = Dir::new();
    let input = dir.path("input.mp4");
    let output = dir.path("existing.mp4");
    let bad = dir.path("corrupt.mp4");
    let missing_output = dir.path("out.mp4");
    fixture(&input, true);
    let original = fs::read(&input).unwrap();
    fs::write(&output, b"keep me").unwrap();
    fs::write(&bad, b"not an mp4").unwrap();
    let before = dir.entries();
    failure(&cli(&[OsStr::new("probe"), bad.as_os_str()]));
    for (op, extra) in [
        ("remux", &[][..]),
        ("remux-ffmpeg", &[][..]),
        ("invert-video", &["25"][..]),
        ("invert-video-gpu", &["25"][..]),
        ("transcode", &[][..]),
        ("hflip", &[][..]),
        ("edit", &["400", "1400", "160", "90"][..]),
    ] {
        failure(&run(op, &input, &output, extra));
        failure(&run(op, &input, &input, extra));
        failure(&run(op, &bad, &missing_output, extra));
        assert_eq!(fs::read(&output).unwrap(), b"keep me");
        assert_eq!(fs::read(&input).unwrap(), original);
        assert_eq!(dir.entries(), before, "{op}: staging files remain");
    }
}

#[test]
fn native_remux_handles_both_moov_positions_without_ffmpeg() {
    let dir = Dir::new();
    let tail = dir.path("tail.mp4");
    let front = dir.path("front.mp4");
    fixture(&tail, true);
    assert!(atom_before(&tail, b"mdat", b"moov"));
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin", "-i"])
        .arg(&tail)
        .args(["-map", "0", "-c", "copy", "-movflags", "+faststart"])
        .arg(&front);
    checked(cmd);
    assert!(atom_before(&front, b"moov", b"mdat"));
    for (input, name) in [(&tail, "tail-out.mp4"), (&front, "front-out.mp4")] {
        let output = dir.path(name);
        let out = Command::new(env!("CARGO_BIN_EXE_ff"))
            .args([OsStr::new("remux"), input.as_os_str(), output.as_os_str()])
            .env("PATH", "")
            .output()
            .unwrap();
        success(&out);
        assert!(atom_before(&output, b"moov", b"mdat"));
        for stream in ["0:v:0", "0:a:0"] {
            let before = packet_hashes(input, stream);
            assert!(!before.is_empty());
            assert_eq!(before, packet_hashes(&output, stream), "{name}: {stream}");
        }
    }
    assert_eq!(dir.entries().len(), 4, "staging files remain");
}

#[test]
fn native_remux_rejects_invalid_chunk_offset_cleanly() {
    let dir = Dir::new();
    let input = dir.path("input.mp4");
    let output = dir.path("out.mp4");
    fixture(&input, true);
    let mut bytes = fs::read(&input).unwrap();
    assert!(atom_before(&input, b"mdat", b"moov"));
    let moov = bytes
        .windows(4)
        .rposition(|window| window == b"moov")
        .unwrap();
    let stco = moov
        + bytes[moov..]
            .windows(4)
            .position(|window| window == b"stco")
            .unwrap();
    assert!(stco >= 4 && stco + 16 <= bytes.len());
    assert!(u32::from_be_bytes(bytes[stco + 8..stco + 12].try_into().unwrap()) > 0);
    assert!(
        (u32::from_be_bytes(bytes[stco + 12..stco + 16].try_into().unwrap()) as usize)
            < bytes.len()
    );
    bytes[stco + 12..stco + 16].copy_from_slice(&u32::MAX.to_be_bytes());
    fs::write(&input, &bytes).unwrap();
    let before = dir.entries();
    let out = run("remux", &input, &output, &[]);
    failure(&out);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(dir.entries(), before, "staging files remain");
    assert_eq!(fs::read(input).unwrap(), bytes);
}

#[test]
fn invert_video_inverts_rgb_and_preserves_audio_packets() {
    let dir = Dir::new();
    let input = dir.path("input.mp4");
    let output = dir.path("inverted.mp4");
    fixture(&input, true);
    success(&run("invert-video", &input, &output, &["25"]));
    let before = rgb_frames(&input);
    let after = rgb_frames(&output);
    let frame_size = 320 * 180 * 3;
    assert_eq!(before.len(), 50 * frame_size);
    assert_eq!(after.len(), before.len());
    for (index, (original, inverted)) in before
        .chunks_exact(frame_size)
        .zip(after.chunks_exact(frame_size))
        .enumerate()
    {
        let error: u64 = original
            .iter()
            .zip(inverted)
            .map(|(&a, &b)| u64::from((255 - a).abs_diff(b)))
            .sum();
        assert!(
            error < 20 * frame_size as u64,
            "frame {index} mean error {}",
            error as f64 / frame_size as f64
        );
    }
    let audio = packet_hashes(&input, "0:a:0");
    assert!(!audio.is_empty());
    assert_eq!(audio, packet_hashes(&output, "0:a:0"));
    assert_eq!(dir.entries().len(), 2, "staging files remain");
}

#[test]
fn invert_video_rejects_invalid_fps_without_output() {
    let dir = Dir::new();
    let input = dir.path("input.mp4");
    let output = dir.path("out.mp4");
    fixture(&input, true);
    let before = dir.entries();
    for op in ["invert-video", "invert-video-gpu"] {
        for fps in [
            "",
            "0",
            "121",
            "4294967296",
            "-1",
            "+1",
            "1.0",
            " 25",
            "25 ",
            "١",
        ] {
            let out = run(op, &input, &output, &[fps]);
            failure(&out);
            assert_eq!(out.status.code(), Some(1), "{op} {fps:?}: {out:?}");
            assert_eq!(dir.entries(), before, "{op} {fps:?}: staging files remain");
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a working Metal device"]
fn metal_video_inversion_matches_cpu() {
    let dir = Dir::new();
    let input = dir.path("input.mp4");
    let cpu = dir.path("cpu.mp4");
    let gpu = dir.path("gpu.mp4");
    fixture(&input, true);
    success(&run("invert-video", &input, &cpu, &["25"]));
    success(&run("invert-video-gpu", &input, &gpu, &["25"]));
    let (a, b) = (rgb_frames(&cpu), rgb_frames(&gpu));
    assert_eq!(a.len(), 50 * 320 * 180 * 3);
    assert_eq!(a.len(), b.len());
    let error: u64 = a
        .iter()
        .zip(&b)
        .map(|(&x, &y)| u64::from(x.abs_diff(y)))
        .sum();
    assert!(
        error < a.len() as u64 * 2,
        "mean RGB difference {}",
        error as f64 / a.len() as f64
    );
    let audio = packet_hashes(&input, "0:a:0");
    assert!(!audio.is_empty());
    assert_eq!(audio, packet_hashes(&gpu, "0:a:0"));
    assert_eq!(dir.entries().len(), 3, "staging files remain");
}
