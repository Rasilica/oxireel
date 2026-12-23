use std::{fs, io::Cursor, process::Command};

#[test]
fn parallel_hevc_matches_serial_at_gop_boundaries() {
    const LEN: usize = 64 * 64 * 3 / 2;
    let frames: Vec<u8> = (0..61 * LEN)
        .map(|i| {
            let p = i % LEN;
            if p < 64 * 64 {
                (16 + (((p % 64 + 5 * (i / LEN)) ^ (p / 64)) % 220)) as u8
            } else {
                128
            }
        })
        .collect();
    for count in [1, 2, 29, 30, 31, 60, 61] {
        let mut input = Cursor::new(Vec::new());
        ff::encode::encode(&frames[..count * LEN], &mut input, 64, 64, 25).unwrap();
        let encode = |threads| {
            let mut output = Cursor::new(Vec::new());
            ff::quality::export_hevc_motion(Cursor::new(input.get_ref()), &mut output, 28, threads)
                .unwrap();
            output.into_inner()
        };
        let reference = encode(1);
        for threads in [2, 3] {
            let bytes = encode(threads);
            assert!(bytes == reference, "{count} frames, {threads} threads");
            let mut decoded = 0;
            ff::mp4::software_hevc(Cursor::new(bytes), 0, false, |w, h, frame| {
                assert_eq!((w, h, frame.len()), (64, 64, LEN));
                decoded += 1;
                Ok(())
            })
            .unwrap();
            assert_eq!(decoded, count);
        }
    }
}

#[test]
fn hevc_motion_is_deterministic_and_validates_options() {
    let dir = std::env::temp_dir().join(format!("ff-hevc-motion-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let output = dir.join("out.mp4");
    let frame = vec![107; 64 * 64 * 3 / 2];
    ff::encode::encode(
        &frame.repeat(31)[..],
        fs::File::create_new(dir.join("in.mp4")).unwrap(),
        64,
        64,
        25,
    )
    .unwrap();
    let run = |q, threads: Option<&str>| {
        Command::new(env!("CARGO_BIN_EXE_ff"))
            .env("PATH", "")
            .current_dir(&dir)
            .args(["hevc-mp4", "in.mp4", "out.mp4", q, "motion"])
            .args(threads)
            .output()
            .unwrap()
    };
    for (q, threads) in [
        ("52", None),
        ("52", Some("2")),
        ("28", Some("0")),
        ("28", Some("4")),
        ("28", Some("+2")),
    ] {
        assert!(!run(q, threads).status.success());
        assert!(!output.exists());
    }
    for q in ["28", "0", "51"] {
        let mut reference = None;
        for threads in [None, Some("1"), Some("2"), Some("3")] {
            let result = run(q, threads);
            assert!(
                result.status.success(),
                "q={q}, threads={threads:?} {}",
                String::from_utf8_lossy(&result.stderr)
            );
            let bytes = fs::read(&output).unwrap();
            assert!(bytes.windows(4).any(|w| w == b"hvc1"));
            if let Some(expected) = &reference {
                assert!(
                    &bytes == expected,
                    "different MP4 for q={q}, threads={threads:?}"
                );
            } else {
                reference = Some(bytes);
            }
            fs::remove_file(&output).unwrap();
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
