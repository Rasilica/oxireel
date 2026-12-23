use std::{fs, path::Path, process::Command};
fn run(dir: &Path, args: &[&str], ok: bool) {
    let o = Command::new(env!("CARGO_BIN_EXE_oxireel"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        o.status.success(),
        ok,
        "{args:?} {}",
        String::from_utf8_lossy(&o.stderr)
    );
}
#[test]
#[ignore = "requires FFmpeg with x265"]
fn hevc_matches_ffmpeg_and_hdr_becomes_sdr() {
    let d = std::env::temp_dir().join(format!("oxireel-hevc-{}", std::process::id()));
    fs::create_dir(&d).unwrap();
    for (depth, pix) in [("8", "yuv420p"), ("10", "yuv420p10le")] {
        let file = format!("{depth}.mp4");
        let mut cmd = Command::new("ffmpeg");
        cmd.current_dir(&d).args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x96:rate=25",
            "-frames:v",
            "12",
            "-c:v",
            "libx265",
            "-x265-params",
            "log-level=error",
            "-tag:v",
            "hvc1",
            "-pix_fmt",
            pix,
        ]);
        if depth == "10" {
            cmd.args([
                "-color_primaries",
                "bt2020",
                "-color_trc",
                "smpte2084",
                "-colorspace",
                "bt2020nc",
            ]);
        }
        assert!(cmd.arg(&file).status().unwrap().success());
        run(&d, &["decode", &file, "out.yuv", "0"], true);
        let raw = fs::read(d.join("out.yuv")).unwrap();
        assert_eq!(raw.len(), 160 * 96 * 12 * 3 / 2);
        fs::remove_file(d.join("out.yuv")).unwrap();
        if depth == "8" {
            let reference = Command::new("ffmpeg")
                .current_dir(&d)
                .args([
                    "-v", "error", "-i", &file, "-pix_fmt", pix, "-f", "rawvideo", "-",
                ])
                .output()
                .unwrap();
            assert!(reference.status.success());
            assert!(reference.stdout == raw);
        }
        // Replace every coded slice with a same-length HEVC filler NAL.
        let mut bytes = fs::read(d.join(&file)).unwrap();
        let mut pos = bytes.windows(4).position(|v| v == b"mdat").unwrap() + 4;
        let end =
            pos - 8 + u32::from_be_bytes(bytes[pos - 8..pos - 4].try_into().unwrap()) as usize;
        while pos < end {
            let n = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 4;
            bytes[pos..pos + 2].copy_from_slice(&[76, 1]);
            bytes[pos + 2..pos + n - 1].fill(255);
            bytes[pos + n - 1] = 128;
            pos += n;
        }
        fs::write(d.join("filler.mp4"), bytes).unwrap();
        run(&d, &["decode", "filler.mp4", "empty", "0"], false);
        assert!(!d.join("empty").exists());
    }
    fs::remove_dir_all(d).unwrap();
}
