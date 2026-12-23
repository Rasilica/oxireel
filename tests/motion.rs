use std::{fs, process::Command};

#[test]
fn motion_roundtrip() {
    let dir = std::env::temp_dir().join(format!("ff-motion-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let input = dir.join("in.mp4");
    let output = dir.join("out.mp4");
    const LEN: usize = 128 * 96 * 3 / 2;
    let pixels: Vec<u8> = (0..52 * LEN)
        .map(|i| {
            let p = i % LEN;
            if p >= 128 * 96 {
                128
            } else {
                (20 + ((p % 128 + i / LEN * 3) ^ (p / 128)) % 210) as u8
            }
        })
        .collect();
    ff::encode::encode(
        &pixels[..],
        fs::File::create_new(&input).unwrap(),
        128,
        96,
        25,
    )
    .unwrap();
    let run = |q, threads: Option<&str>| {
        Command::new(env!("CARGO_BIN_EXE_ff"))
            .env("PATH", "")
            .arg("crf")
            .arg(&input)
            .arg(&output)
            .args([q, "motion"])
            .args(threads)
            .output()
            .unwrap()
    };
    for (q, threads) in [
        ("52", None),
        ("52", Some("2")),
        ("23", Some("0")),
        ("23", Some("4")),
        ("23", Some("+2")),
    ] {
        assert!(!run(q, threads).status.success());
        assert!(!output.exists());
    }
    for q in ["23", "0", "51"] {
        let result = run(q, None);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let mut raw = Vec::new();
        ff::decode::decode(fs::File::open(&output).unwrap(), &mut raw, 0).unwrap();
        assert_eq!(raw.len(), pixels.len());
        let expected = fs::read(&output).unwrap();
        fs::remove_file(&output).unwrap();
        for threads in ["1", "2", "3"] {
            let result = run(q, Some(threads));
            assert!(
                result.status.success(),
                "threads={threads} q={q}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            let actual = fs::read(&output).unwrap();
            assert!(
                actual == expected,
                "different MP4 for threads={threads} q={q}"
            );
            fs::remove_file(&output).unwrap();
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "requires FFmpeg with libx264"]
fn motion_reduces_size_with_bounded_error() {
    let dir = std::env::temp_dir().join(format!("ff-motion-qa-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let run = |tool: &str, args: &[&str]| {
        let mut cmd = Command::new(tool);
        if tool != "ffmpeg" {
            cmd.env("PATH", "");
        }
        let result = cmd.current_dir(&dir).args(args).output().unwrap();
        assert!(
            result.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&result.stderr)
        );
        result.stdout
    };
    run(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=2",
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
    let ff = env!("CARGO_BIN_EXE_ff");
    run(ff, &["crf", "i.mp4", "base.mp4", "23"]);
    run(ff, &["crf", "i.mp4", "motion.mp4", "23", "motion"]);
    let size = |name: &str| fs::metadata(dir.join(name)).unwrap().len();
    assert!(size("motion.mp4") < size("base.mp4"));
    let audio = |name: &str| {
        run(
            "ffmpeg",
            &[
                "-v", "error", "-i", name, "-map", "0:a", "-c", "copy", "-f", "adts", "-",
            ],
        )
    };
    assert_eq!(audio("motion.mp4"), audio("i.mp4"));
    let decode = |name: &str| {
        run(
            "ffmpeg",
            &[
                "-v",
                "error",
                "-xerror",
                "-i",
                name,
                "-an",
                "-fps_mode",
                "passthrough",
                "-f",
                "rawvideo",
                "-",
            ],
        )
    };
    let original = decode("i.mp4");
    assert_eq!(original.len(), 320 * 180 * 3 / 2 * 50);
    let error = |name: &str| {
        let bytes = decode(name);
        assert_eq!(bytes.len(), original.len());
        bytes
            .iter()
            .zip(&original)
            .map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2))
            .sum::<u64>()
    };
    assert!(error("motion.mp4") * 1000 <= error("base.mp4") * 1023);
    fs::remove_dir_all(dir).unwrap();
}
