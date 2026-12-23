use std::{fs, path::Path, process::Command};

fn ffmpeg(dir: &Path, args: &[&str]) -> Vec<u8> {
    let result = Command::new("ffmpeg")
        .current_dir(dir)
        .args(["-nostdin", "-v", "error", "-xerror"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

#[test]
#[ignore = "requires FFmpeg with libx264 and AAC"]
fn hevc_targets_video_only_and_preserves_audio() {
    let dir = std::env::temp_dir().join(format!("ff-rate-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    ffmpeg(
        &dir,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x192:rate=25:duration=8",
            "-f",
            "lavfi",
            "-i",
            "sine=r=48000:d=8",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "in.mp4",
        ],
    );
    let run = |opts: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_ff"))
            .env("PATH", "")
            .current_dir(&dir)
            .args(["hevc-mp4", "in.mp4", "out.mp4"])
            .args(opts)
            .output()
            .unwrap()
    };
    let path = dir.join("out.mp4");
    for bad in ["0", "200001", "+1", "-1", "", "1.5", "4294967296"] {
        assert!(!run(&[&format!("bitrate={bad}")]).status.success());
        assert!(!path.exists());
    }
    for opts in [["28", "bitrate=100"], ["bitrate=100", "dense"]] {
        assert!(!run(&opts).status.success());
        assert!(!path.exists());
    }
    let packets = |name: &str, stream: &str| {
        ffmpeg(
            &dir,
            &["-i", name, "-map", stream, "-c", "copy", "-f", "data", "-"],
        )
    };
    let audio = packets("in.mp4", "0:a");
    assert!(!audio.is_empty());
    for kbps in [1u64, 120, 360, 200_000] {
        let result = run(&[&format!("bitrate={kbps}")]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let data = fs::read(&path).unwrap();
        assert!(data.windows(4).any(|v| v == b"hvc1"));
        assert!(audio == packets("out.mp4", "0:a"));
        let decoded = ffmpeg(
            &dir,
            &[
                "-i",
                "out.mp4",
                "-an",
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "yuv420p",
                "-f",
                "rawvideo",
                "-",
            ],
        );
        assert_eq!(decoded.len(), 200 * 320 * 192 * 3 / 2);
        // Eight seconds, so packet bytes equal average bits per second.
        let bps = packets("out.mp4", "0:v").len() as u64;
        // Both range endpoints are legal but unreachable for this fixture.
        // The encoder must still preserve frames instead of dropping or padding.
        if matches!(kbps, 120 | 360) {
            assert!(
                bps.abs_diff(kbps * 1000) <= kbps * 150,
                "{bps} bps at {kbps} kbps"
            );
        }
        assert!(!run(&["bitrate=200"]).status.success());
        assert!(data == fs::read(&path).unwrap());
        fs::remove_file(&path).unwrap();
    }
    fs::write(dir.join("in.mp4"), b"invalid input").unwrap();
    assert!(!run(&["bitrate=100"]).status.success());
    assert!(!path.exists());
    fs::remove_dir_all(dir).unwrap();
}
