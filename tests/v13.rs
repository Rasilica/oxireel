use std::{fs, process::Command};
#[test]
#[ignore = "requires FFmpeg"]
fn modes() {
    let d = std::env::temp_dir().join(format!("ff13-{}", std::process::id()));
    fs::create_dir(&d).unwrap();
    let run = |args: &[&str], ok: bool| {
        let o = Command::new(env!("CARGO_BIN_EXE_ff"))
            .current_dir(&d)
            .env("PATH", "")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            o.status.success(),
            ok,
            "{args:?} {}",
            String::from_utf8_lossy(&o.stderr)
        );
        assert_eq!(d.join(args[2]).exists(), ok);
    };
    ff::encode::encode(
        &vec![110; 320 * 180 * 3 / 2 * 32][..],
        fs::File::create_new(d.join("i.mp4")).unwrap(),
        320,
        180,
        25,
    )
    .unwrap();
    let check = |name: &str| {
        let o = Command::new("ffmpeg")
            .current_dir(&d)
            .args([
                "-v",
                "error",
                "-xerror",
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
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(o.stdout.len(), 320 * 180 * 3 / 2 * 32);
    };
    for (cmd, file, mode) in [("crf", "f.mp4", "fast"), ("hevc-mp4", "q.mp4", "quality")] {
        run(&[cmd, "i.mp4", file, "25", mode], true);
        check(file);
        if cmd == "hevc-mp4" {
            let bytes = fs::read(d.join(file)).unwrap();
            let i = bytes.windows(4).rposition(|w| w == b"stss").unwrap();
            assert_eq!(&bytes[i + 8..i + 12], &1u32.to_be_bytes());
        }
        run(&[cmd, "i.mp4", "bad.mp4", "52", mode], false);
        run(&[cmd, "i.mp4", "bad.mp4", "25", "invalid"], false);
    }
    #[cfg(feature = "webm")]
    {
        run(&["webm", "i.mp4", "t.webm", "4"], true);
        check("t.webm");
        for n in ["0", "9"] {
            run(&["webm", "i.mp4", "bad.webm", n], false);
        }
    }
    run(&["main10", "i.mp4", "bad.mp4", "pq"], false);
    fs::remove_dir_all(d).unwrap();
}
