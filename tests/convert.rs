use oxireel::encode::{ConvertOptions, convert};
use std::{
    fs,
    io::{self, Cursor},
    process::Command,
};

#[test]
#[ignore = "uses FFmpeg to generate fragmented AVC"]
fn flattened_b_frames_convert_without_external_tools() {
    let dir = std::env::temp_dir().join(format!("oxireel-frag-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    assert!(
        Command::new("ffmpeg")
            .current_dir(&dir)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=96x64:rate=25:duration=1",
                "-c:v",
                "libx264",
                "-bf",
                "2",
                "-g",
                "12",
                "-threads",
                "1",
                "-movflags",
                "frag_keyframe+empty_moov+default_base_moof",
                "in.mp4"
            ])
            .status()
            .unwrap()
            .success()
    );
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_oxireel"))
            .current_dir(&dir)
            .env("PATH", "")
            .args(args)
            .output()
            .unwrap()
    };
    let flat = run(&["flatten", "in.mp4", "flat.mp4"]);
    let result = run(&["convert", "flat.mp4", "out.mp4", "--progress"]);
    fs::remove_dir_all(dir).unwrap();
    assert!(
        flat.status.success(),
        "{}",
        String::from_utf8_lossy(&flat.stderr)
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stderr).contains("frame=25 total=25"));
}

#[test]
fn native_cli_roundtrip() {
    let dir = std::env::temp_dir().join(format!("oxireel-native-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("in.yuv"), vec![128; 32 * 32 * 3 / 2 * 6]).unwrap();
    for args in [
        &["encode", "in.yuv", "in.mp4", "32", "32", "25"][..],
        &["convert", "in.mp4", "fast.mp4", "fps=50", "--progress"],
        &[
            "concat",
            "bitrate=128",
            "joined.mp4",
            "fast.mp4",
            "fast.mp4",
        ],
        &["audio-edit", "joined.mp4", "edited.mp4", "volume=50"],
        &["decode-audio", "edited.mp4", "sound.pcm"],
        &["decode", "edited.mp4", "out.yuv", "0"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_oxireel"))
            .current_dir(&dir)
            .env("PATH", "")
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let pcm = fs::read(dir.join("sound.pcm")).unwrap();
    let video = fs::metadata(dir.join("out.yuv")).unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(video.len(), 24 * 32 * 32 * 3 / 2);
    assert_eq!(pcm.len(), 48000 * 4 * 12 / 25);
    assert!(pcm.iter().all(|&v| v == 0));
}

#[test]
fn cancel_mid_stream() {
    let mut movie = Cursor::new(vec![]);
    oxireel::encode::encode(&vec![128; 32 * 32 * 3 / 2 * 6][..], &mut movie, 32, 32, 25).unwrap();
    let mut frames = vec![];
    let result = convert(
        movie,
        Cursor::new(vec![]),
        ConvertOptions::default(),
        |done, total| {
            assert_eq!(total, 6);
            frames.push(done);
            if done == 3 {
                return Err(io::Error::other("cancelled"));
            }
            Ok(())
        },
    );
    assert_eq!(result.unwrap_err().to_string(), "cancelled");
    assert_eq!(frames, [0, 1, 2, 3]);
}

#[test]
#[ignore = "needs ffmpeg for fixtures"]
fn fractional_audio_and_selection() {
    let dir = std::env::temp_dir().join(format!("oxireel-ntsc-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let fixture = Command::new("ffmpeg")
        .current_dir(&dir)
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=96x64:rate=30000/1001:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=789:sample_rate=48000:duration=2",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "1:a",
            "-c:v",
            "libx264",
            "-threads",
            "1",
            "-c:a",
            "aac",
            "in.mp4",
        ])
        .status()
        .unwrap();
    assert!(fixture.success());
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_oxireel"))
            .current_dir(&dir)
            .env("PATH", "")
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&["convert", "in.mp4", "out.mp4", "audio=1", "--progress"]);
    let decoded = run(&["decode-audio", "out.mp4", "out.pcm"]);
    let length = fs::metadata(dir.join("out.pcm")).map(|m| m.len()).ok();
    let cancelled = run(&["convert", "in.mp4", "cancel.mp4", "cancel-file=in.mp4"]);
    assert!(!dir.join("cancel.mp4").exists());
    fs::remove_dir_all(dir).unwrap();
    assert!(!cancelled.status.success());
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("frame=60 total=60"));
    assert!(decoded.status.success());
    assert_eq!(length, Some(384000));
}
