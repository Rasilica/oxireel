use std::{fs, process::Command, time::Instant};
fn cli(dir: &std::path::Path, args: &[&str]) -> Vec<u8> {
    let result = Command::new(env!("CARGO_BIN_EXE_ff"))
        .current_dir(dir)
        .env("PATH", "")
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}
#[test]
fn paced_and_options() {
    let dir = std::env::temp_dir().join(format!(
        "ff8-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&dir).unwrap();
    ff::encode::encode(
        &vec![100; 64 * 64 * 3 / 2 * 30][..],
        fs::File::create_new(dir.join("i.mp4")).unwrap(),
        64,
        64,
        25,
    )
    .unwrap();
    cli(
        &dir,
        &["-i", "i.mp4", "-qp", "30", "-preset", "fast", "o.mp4"],
    );
    for (flag, value) in [("-qp", "52"), ("-preset", "bogus")] {
        let output = Command::new(env!("CARGO_BIN_EXE_ff"))
            .current_dir(&dir)
            .args(["-i", "i.mp4", flag, value, "bad.mp4"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(!dir.join("bad.mp4").exists());
    }
    let reference = cli(&dir, &["stream", "o.mp4"]);
    let start = Instant::now();
    assert_eq!(cli(&dir, &["live", "o.mp4"]), reference);
    assert!(start.elapsed().as_millis() >= 980);
    fs::remove_dir_all(dir).unwrap();
}
#[cfg(feature = "webm")]
#[test]
#[ignore = "reference FFmpeg"]
fn modern_webm() {
    let dir = std::env::temp_dir().join(format!("ff8codec-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    for (codec, name) in [("libvpx-vp9", "v.webm"), ("libaom-av1", "a.webm")] {
        assert!(
            Command::new("ffmpeg")
                .current_dir(&dir)
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=98x66:rate=25",
                    "-frames:v",
                    "12",
                    "-c:v",
                    codec,
                    "-cpu-used",
                    "6",
                    name
                ])
                .status()
                .unwrap()
                .success()
        );
        let reference = Command::new("ffmpeg")
            .current_dir(&dir)
            .args([
                "-v", "error", "-i", name, "-f", "rawvideo", "-pix_fmt", "yuv420p", "-",
            ])
            .output()
            .unwrap();
        assert!(reference.status.success());
        assert_eq!(reference.stdout.len(), 98 * 66 * 3 / 2 * 12);
        cli(&dir, &["decode", name, "raw", "0"]);
        assert!(
            fs::read(dir.join("raw")).unwrap() == reference.stdout,
            "{codec}"
        );
        cli(&dir, &["import", name, "o.mp4"]);
        cli(&dir, &["decode", "o.mp4", "round", "0"]);
        assert_eq!(
            fs::metadata(dir.join("round")).unwrap().len(),
            reference.stdout.len() as u64
        );
        for f in ["raw", "round", "o.mp4"] {
            fs::remove_file(dir.join(f)).unwrap();
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
