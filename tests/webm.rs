#![cfg(feature = "webm")]
use std::{fs, path::Path, process::Command};

fn run(dir: &Path, tool: &str, args: &[&str]) -> Vec<u8> {
    let mut cmd = Command::new(tool);
    if tool != "ffmpeg" {
        cmd.env("PATH", "");
    }
    let result = cmd.current_dir(dir).args(args).output().unwrap();
    assert!(
        result.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

fn decoded(dir: &Path, map: &str, format: &str) -> Vec<u8> {
    run(
        dir,
        "ffmpeg",
        &[
            "-v",
            "error",
            "-xerror",
            "-i",
            "out.webm",
            "-map",
            map,
            "-fps_mode",
            "passthrough",
            "-f",
            format,
            "-",
        ],
    )
}

#[test]
fn silent_video_has_a_duration_and_threads_are_limited() {
    let dir = std::env::temp_dir().join(format!("oxireel-webm-silent-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    oxireel::encode::encode(
        &vec![110; 32 * 32 * 3 / 2 * 25][..],
        fs::File::create_new(dir.join("in.mp4")).unwrap(),
        32,
        32,
        25,
    )
    .unwrap();
    let oxireel = env!("CARGO_BIN_EXE_oxireel");
    run(&dir, oxireel, &["webm", "in.mp4", "out.webm"]);
    let webm = fs::read(dir.join("out.webm")).unwrap();
    assert!(
        webm.windows(8).any(|b| b == 1000f64.to_be_bytes()),
        "missing duration"
    );
    for threads in ["0", "9"] {
        let result = Command::new(oxireel)
            .current_dir(&dir)
            .args(["webm", "in.mp4", "bad.webm", threads])
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(!dir.join("bad.webm").exists());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "requires FFmpeg with libx264 and AAC"]
fn keeps_every_frame_and_sample() {
    let dir = std::env::temp_dir().join(format!("oxireel-webm-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    run(
        &dir,
        "ffmpeg",
        &[
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=96x64:rate=25:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=d=1",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "in.mp4",
        ],
    );
    let oxireel = env!("CARGO_BIN_EXE_oxireel");
    for threads in [None, Some("4")] {
        let mut args = vec!["webm", "in.mp4", "out.webm"];
        args.extend(threads);
        run(&dir, oxireel, &args);
        assert_eq!(decoded(&dir, "0:a", "s16le").len(), 48000 * 4);
        assert_eq!(decoded(&dir, "0:v", "rawvideo").len(), 25 * 96 * 64 * 3 / 2);
        fs::remove_file(dir.join("out.webm")).unwrap();
    }
    fs::remove_dir_all(dir).unwrap();
}
