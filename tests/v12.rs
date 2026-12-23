use std::{fs, process::Command};
#[test]
#[ignore = "requires ffmpeg"]
fn export() {
    let d = std::env::temp_dir().join(format!("ff12-{}", std::process::id()));
    fs::create_dir(&d).unwrap();
    let run = |tool: &str, args: &[&str]| {
        let mut cmd = Command::new(tool);
        if tool != "ffmpeg" {
            cmd.env("PATH", "");
        }
        let r = cmd.current_dir(&d).args(args).output().unwrap();
        assert!(
            r.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&r.stderr)
        );
        r.stdout
    };
    let ff = env!("CARGO_BIN_EXE_ff");
    run(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=96x64:rate=25:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=r=48000:d=2",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "i.mp4",
        ],
    );
    let audio = |p: &str| {
        run(
            "ffmpeg",
            &[
                "-v", "error", "-i", p, "-map", "0:a", "-c", "copy", "-f", "adts", "-",
            ],
        )
    };
    let original = audio("i.mp4");
    assert!(!original.is_empty());
    for (cmd, file, q) in [
        ("hevc-mp4", "h.mp4", "28"),
        ("crf", "a.mp4", "18"),
        ("crf", "b.mp4", "36"),
    ] {
        run(ff, &[cmd, "i.mp4", file, q]);
        assert_eq!(audio(file), original);
        assert_eq!(
            run(
                "ffmpeg",
                &[
                    "-v",
                    "error",
                    "-xerror",
                    "-i",
                    file,
                    "-an",
                    "-fps_mode",
                    "passthrough",
                    "-f",
                    "rawvideo",
                    "-"
                ]
            )
            .len(),
            96 * 64 * 3 / 2 * 50
        );
        let data = fs::read(d.join(file)).unwrap();
        assert!(
            data.windows(4)
                .any(|s| s == if cmd == "crf" { b"avc1" } else { b"hvc1" })
        );
        assert!(
            !Command::new(ff)
                .current_dir(&d)
                .args([cmd, "i.mp4", "bad.mp4", "52"])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(!d.join("bad.mp4").exists());
    }
    assert!(
        fs::metadata(d.join("a.mp4")).unwrap().len() > fs::metadata(d.join("b.mp4")).unwrap().len()
    );
    run(ff, &["decode-hevc-rust", "h.mp4", "out.yuv", "8"]);
    assert_eq!(
        fs::metadata(d.join("out.yuv")).unwrap().len(),
        96 * 64 * 3 / 2 * 50
    );
    fs::remove_dir_all(d).unwrap();
}
