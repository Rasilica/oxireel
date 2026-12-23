use std::{fs, process::Command};
#[test]
fn rtmp_retries_only_requested_connections() {
    use std::{
        net::TcpListener,
        time::{Duration, Instant},
    };
    let d = std::env::temp_dir().join(format!("ff11-net-{}", std::process::id()));
    fs::create_dir(&d).unwrap();
    ff::encode::encode(
        &[100; 6144][..],
        fs::File::create_new(d.join("in.mp4")).unwrap(),
        64,
        64,
        25,
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("rtmp://{}/live/test", listener.local_addr().unwrap());
    let mut child = Command::new(env!("CARGO_BIN_EXE_ff"))
        .current_dir(&d)
        .args(["send", "in.mp4", &url, "2"])
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let mut connections = 0;
    loop {
        if let Ok((stream, _)) = listener.accept() {
            drop(stream);
            connections += 1;
        }
        if let Some(status) = child.try_wait().unwrap() {
            assert!(!status.success());
            break;
        }
        if start.elapsed() > Duration::from_secs(8) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("connection timeout");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    fs::remove_dir_all(d).unwrap();
    assert_eq!(connections, 3);
}

#[test]
#[ignore = "needs ffmpeg with libx264 and libvorbis"]
fn roundtrip() {
    let d = std::env::temp_dir().join(format!("ff11-{}", std::process::id()));
    fs::create_dir(&d).unwrap();
    let run = |tool: &str, args: &[&str]| {
        let r = Command::new(tool)
            .current_dir(&d)
            .args(args)
            .output()
            .unwrap();
        assert!(
            r.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&r.stderr)
        );
    };
    let ff = env!("CARGO_BIN_EXE_ff");
    let raw = vec![103; 64 * 64 * 3 / 2 * 3];
    ff::encode::encode(
        &raw[..],
        fs::File::create_new(d.join("i.mp4")).unwrap(),
        64,
        64,
        25,
    )
    .unwrap();
    run(ff, &["convert", "i.mp4", "a.mp4", "bitrate=100"]);
    run(ff, &["crf-ffmpeg", "i.mp4", "b.mp4", "21"]);
    run(ff, &["encode-hevc-rust", "i.mp4", "c.hevc", "25"]);
    for path in ["a.mp4", "b.mp4", "c.hevc"] {
        let out = format!("{path}.yuv");
        run(
            "ffmpeg",
            &[
                "-v", "error", "-xerror", "-i", path, "-f", "rawvideo", "-pix_fmt", "yuv420p", &out,
            ],
        );
        let bytes = fs::read(d.join(out)).unwrap();
        assert_eq!(bytes.len(), raw.len());
        assert!(bytes.iter().all(|x| x.abs_diff(103) <= 5));
    }
    run(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=d=0.2:r=48000",
            "-c:a",
            "libvorbis",
            "i.ogg",
        ],
    );
    run(ff, &["mix", "o.wav", "i.ogg"]);
    assert!(
        fs::read(d.join("o.wav")).unwrap()[44..]
            .iter()
            .any(|&x| x != 0)
    );
    for args in [
        &["convert", "i.mp4", "bad", "bitrate=0"][..],
        &["convert", "i.mp4", "bad", "bitrate=100", "qp=20"],
        &["crf-ffmpeg", "i.mp4", "bad", "52"],
        &["encode-hevc-rust", "i.mp4", "bad", "52"],
    ] {
        assert!(
            !Command::new(ff)
                .current_dir(&d)
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(!d.join("bad").exists());
    }
    fs::remove_dir_all(d).unwrap();
}
