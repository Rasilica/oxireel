use std::{fs, process::Command};
#[test]
#[ignore = "requires ffmpeg with libx264 libvpx libopus and AAC"]
fn delivery_roundtrip() {
    let dir = std::env::temp_dir().join(format!("ff-delivery-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let run = |exe: &str, args: &[&str]| {
        let o = Command::new(exe)
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&o.stderr)
        );
        o.stdout
    };
    let ff = env!("CARGO_BIN_EXE_ff");
    for file in ["tone.mp3", "tone.flac"] {
        run(
            "ffmpeg",
            &["-v", "error", "-f", "lavfi", "-i", "sine=d=1:r=48000", file],
        );
    }
    run(ff, &["mix", "mix.wav", "tone.mp3", "tone.flac"]);
    assert_eq!(fs::metadata(dir.join("mix.wav")).unwrap().len(), 192044);
    run(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=96x64:rate=25:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=d=1",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "a.mp4",
        ],
    );
    run(
        ff,
        &[
            "transition-ffmpeg",
            "a.mp4",
            "a.mp4",
            "out.mp4",
            "200",
            "fade",
        ],
    );
    let info = ff::mp4::probe(fs::File::open(dir.join("out.mp4")).unwrap()).unwrap();
    assert!(
        info.duration_ms.abs_diff(1800) <= 40,
        "{}",
        info.duration_ms
    );
    assert_eq!(info.tracks.len(), 2);
    run(ff, &["webm-ffmpeg", "a.mp4", "out.webm"]);
    assert!(
        fs::read(dir.join("out.webm"))
            .unwrap()
            .starts_with(&[26, 69, 223, 163])
    );
    let native = |args: &[&str]| {
        let o = Command::new(ff)
            .current_dir(&dir)
            .env("PATH", "")
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&o.stderr)
        );
        o.stdout
    };
    native(&["transition", "a.mp4", "a.mp4", "fade.mp4", "200", "fade"]);
    native(&["decode-audio", "fade.mp4", "fade.pcm"]);
    assert_eq!(
        fs::metadata(dir.join("fade.pcm")).unwrap().len(),
        1800 * 48 * 4
    );
    #[cfg(feature = "webm")]
    {
        native(&["webm", "a.mp4", "native.webm"]);
        let pcm = run(
            "ffmpeg",
            &[
                "-v",
                "error",
                "-xerror",
                "-i",
                "native.webm",
                "-map",
                "0:a",
                "-f",
                "s16le",
                "-",
            ],
        );
        assert_eq!(pcm.len(), 48000 * 4);
        let frames = run(
            "ffmpeg",
            &[
                "-v",
                "error",
                "-xerror",
                "-i",
                "native.webm",
                "-map",
                "0:v",
                "-fps_mode",
                "passthrough",
                "-f",
                "rawvideo",
                "-",
            ],
        );
        assert_eq!(frames.len(), 25 * 96 * 64 * 3 / 2);
    }
    fs::write(dir.join("native.mp4"), native(&["stream", "a.mp4"])).unwrap();
    let hashes = |file: &str| {
        run(
            "ffmpeg",
            &[
                "-v",
                "error",
                "-i",
                file,
                "-map",
                "0:v",
                "-map",
                "0:a",
                "-c",
                "copy",
                "-f",
                "streamhash",
                "-",
            ],
        )
    };
    assert_eq!(hashes("a.mp4"), hashes("native.mp4"));
    let stream = run(ff, &["stream-ffmpeg", "a.mp4"]);
    assert!(stream.windows(4).any(|w| w == b"moof"));
    fs::write(dir.join("pipe.mp4"), stream).unwrap();
    let first = |file: &str| {
        String::from_utf8(run(
            "ffmpeg",
            &[
                "-v",
                "error",
                "-i",
                file,
                "-map",
                "0:v",
                "-frames:v",
                "1",
                "-fps_mode",
                "passthrough",
                "-f",
                "framehash",
                "-",
            ],
        ))
        .unwrap()
        .lines()
        .last()
        .unwrap()
        .to_owned()
    };
    assert_eq!(first("a.mp4"), first("pipe.mp4"));
    assert_eq!(first("a.mp4"), first("native.mp4"));
    for file in ["out.mp4", "out.webm", "pipe.mp4"] {
        run(
            "ffmpeg",
            &[
                "-v", "error", "-xerror", "-i", file, "-map", "0:v", "-map", "0:a", "-f", "null",
                "-",
            ],
        );
    }
    fs::remove_dir_all(dir).unwrap();
}
