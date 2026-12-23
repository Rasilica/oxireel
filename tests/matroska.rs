use std::{fs, path::Path, process::Command};
fn run(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new(env!("CARGO_BIN_EXE_oxireel"))
        .env("PATH", "")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}
#[test]
#[ignore = "uses ffmpeg for fixtures and reference decoding"]
fn converts_mkv_and_vp8_webm() {
    let dir = std::env::temp_dir().join(format!("oxireel-matroska-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    for (name, codec, audio) in [
        ("in.mkv", "libx264", "aac"),
        ("in.webm", "libvpx", "libopus"),
    ] {
        let status = Command::new("ffmpeg")
            .current_dir(&dir)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=96x64:r=25:d=1",
                "-f",
                "lavfi",
                "-i",
                "sine=r=48000:d=1",
                "-c:v",
                codec,
                "-c:a",
                audio,
                name,
            ])
            .status()
            .unwrap();
        assert!(status.success());
        let info = String::from_utf8(run(&dir, &["probe", name])).unwrap();
        assert!(info.contains(if codec == "libx264" {
            "V_MPEG4/ISO/AVC"
        } else {
            "V_VP8"
        }));
        let pkt = format!("{name}.bin");
        run(&dir, &["extract", name, &pkt, "0", "0"]);
        assert!(fs::metadata(dir.join(pkt)).unwrap().len() > 0);
        let yuv = format!("{name}.yuv");
        run(&dir, &["decode", name, &yuv, "0"]);
        let reference = Command::new("ffmpeg")
            .current_dir(&dir)
            .args([
                "-v",
                "error",
                "-i",
                name,
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "yuv420p",
                "-f",
                "rawvideo",
                "-",
            ])
            .output()
            .unwrap();
        assert!(reference.status.success());
        assert_eq!(reference.stdout.len(), 25 * 96 * 64 * 3 / 2);
        assert!(reference.stdout == fs::read(dir.join(yuv)).unwrap());
        let out = format!("{name}.mp4");
        run(&dir, &["convert", name, &out]);
        let pcm = format!("{name}.pcm");
        run(&dir, &["decode-audio", &out, &pcm]);
        assert_eq!(fs::metadata(dir.join(pcm)).unwrap().len(), 48000 * 4);
        if codec == "libvpx" {
            // FFmpeg writes these first two video blocks in the same cluster.
            let mut bytes = fs::read(dir.join(name)).unwrap();
            let positions = [0, 1].map(|i| {
                let packet = format!("frame{i}");
                run(&dir, &["extract", name, &packet, "0", &i.to_string()]);
                let data = fs::read(dir.join(packet)).unwrap();
                bytes.windows(data.len()).position(|s| s == data).unwrap() - 3
            });
            for j in 0..2 {
                bytes.swap(positions[0] + j, positions[1] + j);
            }
            fs::write(dir.join("swapped.webm"), bytes).unwrap();
            let swapped = Command::new(env!("CARGO_BIN_EXE_oxireel"))
                .current_dir(&dir)
                .env("PATH", "")
                .args(["convert", "swapped.webm", "wrong.mp4", "mute"])
                .output()
                .unwrap();
            assert!(
                !swapped.status.success(),
                "reversed VP8 timestamps accepted"
            );
            assert!(!dir.join("wrong.mp4").exists());
            assert!(
                Command::new("ffmpeg")
                    .current_dir(&dir)
                    .args([
                        "-v",
                        "error",
                        "-i",
                        name,
                        "-c:v",
                        "copy",
                        "-af",
                        r"asetpts=PTS+gte(T\,0.5)*0.5/TB",
                        "-c:a",
                        "libopus",
                        "gap.webm"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
            // The second half of the sound now plays after the video.
            run(&dir, &["convert", "gap.webm", "gap.mp4"]);
            run(&dir, &["decode-audio", "gap.mp4", "gap.pcm"]);
            let pcm = fs::read(dir.join("gap.pcm")).unwrap();
            assert_eq!(pcm.len(), 48000 * 4);
            let peak = |part: &[u8]| {
                let samples = part.as_chunks::<2>().0.iter();
                samples.map(|&s| i16::from_le_bytes(s).unsigned_abs()).max()
            };
            assert!(peak(&pcm[..46 * 48 * 40]) > Some(3000));
            assert!(
                peak(&pcm[54 * 48 * 40..]) < Some(100),
                "audio gap collapsed"
            );
            run(&dir, &["convert", "gap.webm", "mute.mp4", "mute"]);
        }
        let json = String::from_utf8(run(&dir, &["probe", &out])).unwrap();
        assert!(
            json.contains("mp4a") && json.contains("avc1") && json.contains("1000"),
            "{json}"
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "uses ffmpeg for fixtures"]
fn conversion_options_apply_to_mkv() {
    let dir = std::env::temp_dir().join(format!("oxireel-matroska-options-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let status = Command::new("ffmpeg")
        .current_dir(&dir)
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=96x64:r=25:d=1",
            "-c:v",
            "libx264",
            "in.mkv",
        ])
        .status()
        .unwrap();
    assert!(status.success());
    let size = |name: &str| fs::metadata(dir.join(name)).unwrap().len();
    run(&dir, &["convert", "in.mkv", "fine.mp4", "qp=10"]);
    run(&dir, &["convert", "in.mkv", "coarse.mp4", "qp=45", "gray"]);
    assert!(size("fine.mp4") > 2 * size("coarse.mp4"));
    run(&dir, &["decode", "coarse.mp4", "gray.yuv", "0"]);
    let raw = fs::read(dir.join("gray.yuv")).unwrap();
    assert_eq!(raw.len(), 25 * 96 * 64 * 3 / 2);
    assert!(raw[96 * 64..96 * 64 * 3 / 2].iter().all(|&c| c == 128));

    let oxireel = |options: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_oxireel"))
            .current_dir(&dir)
            .env("PATH", "")
            .args(["convert", "in.mkv", "out.mp4"])
            .args(options)
            .output()
            .unwrap()
    };
    for option in ["fps=25", "audio=0", "hflip", "parallel", "qp=52"] {
        assert!(!oxireel(&[option]).status.success(), "{option}");
        assert!(!dir.join("out.mp4").exists(), "{option}");
    }
    let cancel = format!("cancel-file={}", dir.join("in.mkv").display());
    assert!(!oxireel(&[&cancel]).status.success());
    assert!(!dir.join("out.mp4").exists());
    let progress = oxireel(&["--progress"]);
    assert!(progress.status.success());
    let lines = String::from_utf8(progress.stderr).unwrap();
    assert_eq!(lines.lines().count(), 26);
    assert!(lines.ends_with("frame=25 total=25\n"));
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "webm")]
#[test]
#[ignore = "reference FFmpeg"]
fn converts_vp9_and_av1_webm() {
    let dir = std::env::temp_dir().join(format!("oxireel-webm-input-{}", std::process::id()));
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
        run(&dir, &["decode", name, "raw", "0"]);
        assert!(
            fs::read(dir.join("raw")).unwrap() == reference.stdout,
            "{codec}"
        );
        run(&dir, &["convert", name, "o.mp4"]);
        run(&dir, &["decode", "o.mp4", "round", "0"]);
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
