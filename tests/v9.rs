use std::{fs, path::Path, process::Command};
fn run(dir: &Path, args: &[&str], ok: bool) {
    let o = Command::new(env!("CARGO_BIN_EXE_ff"))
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
fn parallel_gops() {
    let d = std::env::temp_dir().join(format!("ff9-{}", std::process::id()));
    fs::create_dir(&d).unwrap();
    let data: Vec<_> = (0..35).flat_map(|x| vec![x * 5; 64 * 64 * 3 / 2]).collect();
    ff::encode::encode(
        &data[..],
        fs::File::create_new(d.join("i.mp4")).unwrap(),
        64,
        64,
        25,
    )
    .unwrap();
    for n in ["1", "4"] {
        run(&d, &["gop", "i.mp4", n, n], true);
    }
    assert_eq!(
        fs::read(d.join("1")).unwrap(),
        fs::read(d.join("4")).unwrap()
    );
    run(&d, &["decode", "4", "raw", "0"], true);
    assert_eq!(
        fs::metadata(d.join("raw")).unwrap().len() as usize,
        data.len()
    );
    for n in ["0", "9"] {
        run(&d, &["gop", "i.mp4", "bad", n], false);
        assert!(!d.join("bad").exists());
    }
    run(&d, &["gop", "i.mp4", "compact.mp4", "4", "compact"], true);
    run(&d, &["ts", "compact.mp4", "test.ts"], true);
    let stream = fs::read(d.join("test.ts")).unwrap();
    assert!(
        !stream.is_empty()
            && stream.as_chunks::<188>().1.is_empty()
            && stream.as_chunks::<188>().0.iter().all(|p| p[0] == 0x47)
    );
    run(&d, &["decode-hevc", "i.mp4", "bad", "10"], false);
    assert!(!d.join("bad").exists());
    fs::remove_dir_all(d).unwrap();
}
#[test]
#[ignore = "requires FFmpeg with x265"]
fn hevc_reference() {
    let d = std::env::temp_dir().join(format!("ff9h-{}", std::process::id()));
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
        #[cfg(target_os = "macos")]
        run(&d, &["decode-hevc", &file, depth, depth], true);
        run(&d, &["decode-hevc-rust", &file, "rust", depth], true);
        if depth == "10" {
            run(&d, &["tonemap-pq", &file, "sdr.yuv"], true);
            assert_eq!(
                fs::metadata(d.join("sdr.yuv")).unwrap().len(),
                160 * 96 * 12 * 3 / 2
            );
        }
        let reference = Command::new("ffmpeg")
            .current_dir(&d)
            .args([
                "-v", "error", "-i", &file, "-pix_fmt", pix, "-f", "rawvideo", "-",
            ])
            .output()
            .unwrap();
        assert!(reference.status.success());
        assert!(reference.stdout == fs::read(d.join("rust")).unwrap());
        fs::remove_file(d.join("rust")).unwrap();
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
        run(
            &d,
            &["decode-hevc-rust", "filler.mp4", "empty", depth],
            false,
        );
        assert!(!d.join("empty").exists());
        #[cfg(target_os = "macos")]
        assert!(
            reference.stdout == fs::read(d.join(depth)).unwrap(),
            "{depth} bit mismatch"
        );
    }
    fs::remove_dir_all(d).unwrap();
}
