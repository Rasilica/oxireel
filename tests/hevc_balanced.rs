use std::{fs, process::Command};

#[test]
#[ignore = "requires FFmpeg with libx264 and AAC"]
fn balanced_and_adaptive_keep_frames_audio_and_four_second_keys() {
    let dir = std::env::temp_dir().join(format!("ff-balanced-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let ffmpeg = |args: &[&str]| {
        let result = Command::new("ffmpeg")
            .current_dir(&dir)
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
    };
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x96:rate=25:duration=4.04",
        "-f",
        "lavfi",
        "-i",
        "sine=r=48000:d=4.04",
        "-c:v",
        "libx264",
        "-c:a",
        "aac",
        "in.mp4",
    ]);
    let run = |opts: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_ff"))
            .env("PATH", "")
            .current_dir(&dir)
            .args(["hevc-mp4", "in.mp4", "out.mp4"])
            .args(opts)
            .output()
            .unwrap()
    };
    let audio = |name: &str| ffmpeg(&["-i", name, "-map", "0:a", "-c", "copy", "-f", "adts", "-"]);
    let source = audio("in.mp4");
    assert!(!source.is_empty());
    let path = dir.join("out.mp4");
    let mut reference = Vec::new();
    for preset in [
        "dense",
        "dense-parallel",
        "archive",
        "lean",
        "efficient",
        "balanced",
        "adaptive",
    ] {
        for args in [&["52", preset][..], &["28", preset, "2"]] {
            assert!(!run(args).status.success());
            assert!(!path.exists());
        }
        for qp in ["28", "0", "51"] {
            let result = run(&[qp, preset]);
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            let bytes = fs::read(&path).unwrap();
            if preset == "dense" {
                reference.push(bytes.clone());
            } else if preset == "dense-parallel" {
                assert!(bytes == reference.remove(0), "changed MP4 for QP {qp}");
            }
            assert!(bytes.windows(4).any(|w| w == b"hvc1"));
            let key = bytes.windows(4).rposition(|w| w == b"stss").unwrap();
            assert_eq!(
                &bytes[key + 8..key + 20],
                &[0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 101]
            );
            let video = ffmpeg(&[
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
            ]);
            assert_eq!(video.len(), 101 * 160 * 96 * 3 / 2);
            assert!(audio("out.mp4") == source);
            fs::remove_file(&path).unwrap();
        }
    }
    // Repeated frames, a moving GOP and an unpaired last key. A count
    // alone would not catch a reordered or duplicated worker reply.
    let levels = [
        32u8, 32, 32, 32, 32, 32, 32, 32, 64, 192, 80, 176, 96, 160, 112, 144, 216,
    ];
    let input: Vec<u8> = levels
        .iter()
        .flat_map(|&y| std::iter::repeat_n(y, 64 * 64).chain(std::iter::repeat_n(128, 64 * 32)))
        .collect();
    fs::write(dir.join("levels.yuv"), input).unwrap();
    ffmpeg(&[
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "yuv420p",
        "-s",
        "64x64",
        "-r",
        "2",
        "-i",
        "levels.yuv",
        "-c:v",
        "libx264",
        "-qp",
        "12",
        "in.mp4",
    ]);
    let mut dense = Vec::new();
    for preset in [
        "dense",
        "dense-parallel",
        "archive",
        "lean",
        "efficient",
        "adaptive",
    ] {
        assert!(run(&["28", preset]).status.success());
        if preset == "dense" {
            dense = fs::read(&path).unwrap();
        } else if preset == "dense-parallel" {
            assert!(dense == fs::read(&path).unwrap(), "changed GOP order");
        } else if preset == "lean" {
            // Quiet, high motion and a lone key must share a single hvcC.
            let bytes = fs::read(&path).unwrap();
            assert_eq!(bytes.windows(4).filter(|w| *w == b"hvcC").count(), 1);
        }
        let video = ffmpeg(&[
            "-i",
            "out.mp4",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "rawvideo",
            "-",
        ]);
        let size = 64 * 64 * 3 / 2;
        assert_eq!(video.len(), levels.len() * size);
        for (index, (frame, expected)) in video.chunks_exact(size).zip(levels).enumerate() {
            let mean = frame[..4096].iter().map(|&x| u32::from(x)).sum::<u32>() / 4096;
            assert!(
                mean.abs_diff(u32::from(expected)) <= 4,
                "frame {index} has luma {mean}, expected {expected}"
            );
        }
        fs::remove_file(&path).unwrap();
    }
    // 60 NTSC frames last 2.002 seconds. AAC ends 2 ms earlier.
    ffmpeg(&[
        "-y",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=96x64:rate=30000/1001:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=r=48000:d=2",
        "-c:v",
        "libx264",
        "-c:a",
        "aac",
        "in.mp4",
    ]);
    let packets = audio("in.mp4");
    for mode in ["dense", "dense-parallel", "archive", "lean"] {
        let result = run(&["28", mode]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(audio("out.mp4") == packets);
        fs::remove_file(&path).unwrap();
    }
    fs::remove_dir_all(dir).unwrap();
}
