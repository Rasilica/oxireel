use std::{fs, path::Path, process::Command};

fn packets(path: &Path, track: &str) -> Vec<String> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-i"])
        .arg(path)
        .args(["-map", track, "-c", "copy", "-f", "framehash", "-"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| l.starts_with("0,"))
        .map(|l| l.split(',').nth(5).unwrap().trim().to_owned())
        .collect()
}
#[test]
#[ignore = "requires FFmpeg with libx264 and AAC"]
fn native_vod_keeps_b_frames_and_aac() {
    let dir = std::env::temp_dir().join(format!("ff-vod-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let input = dir.join("in.mp4");
    assert!(
        Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=96x64:rate=25:duration=5",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=5:sample_rate=48000",
                "-c:v",
                "libx264",
                "-g",
                "50",
                "-sc_threshold",
                "0",
                "-bf",
                "2",
                "-c:a",
                "aac"
            ])
            .arg(&input)
            .status()
            .unwrap()
            .success()
    );
    for op in ["hls", "dash"] {
        assert!(
            Command::new(env!("CARGO_BIN_EXE_ff"))
                .env("PATH", "")
                .arg(op)
                .arg(&input)
                .arg(dir.join(op))
                .status()
                .unwrap()
                .success()
        );
    }
    let mpd = fs::read_to_string(dir.join("dash/index.mpd")).unwrap();
    assert_eq!(mpd.matches("<S t=").count(), 6);
    for (kind, track) in [("video", "0:v:0"), ("audio", "0:a:0")] {
        let source = packets(&input, track);
        if kind == "video" {
            assert_eq!(source.len(), 125)
        } else {
            assert!(source.len() >= 235)
        }
        assert_eq!(packets(&dir.join("hls/index.m3u8"), track), source);
        let mut bytes = fs::read(dir.join(format!("dash/{kind}-init.mp4"))).unwrap();
        for i in 1..=3 {
            bytes.extend(fs::read(dir.join(format!("dash/{kind}-{i}.m4s"))).unwrap())
        }
        let path = dir.join(format!("{kind}.mp4"));
        fs::write(&path, bytes).unwrap();
        assert_eq!(packets(&path, track), source);
    }
    fs::remove_dir_all(dir).unwrap();
}
