use std::{fs, path::Path, process::Command};
fn run(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new(env!("CARGO_BIN_EXE_ff"))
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
fn cabac_and_batch() {
    let dir = std::env::temp_dir().join(format!("ff7b-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    ff::encode::encode(
        &vec![94; 64 * 64 * 3 / 2 * 25][..],
        fs::File::create_new(dir.join("a.mp4")).unwrap(),
        64,
        64,
        25,
    )
    .unwrap();
    run(&dir, &["convert", "a.mp4", "b.mp4", "parallel", "cabac"]);
    let data = fs::read(dir.join("b.mp4")).unwrap();
    let at = data.windows(4).position(|w| w == b"avcC").unwrap();
    assert_eq!(data[at + 5], 77);
    run(&dir, &["batch", "2", "out", "a.mp4", "b.mp4"]);
    for file in ["out/a.mp4", "out/b.mp4"] {
        let mut raw = vec![];
        ff::decode::decode(fs::File::open(dir.join(file)).unwrap(), &mut raw, 0).unwrap();
        assert_eq!(raw.len(), 64 * 64 * 3 / 2 * 25);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "uses ffmpeg for fixtures and reference decoding"]
fn mkv_webm_import() {
    let dir = std::env::temp_dir().join(format!("ff7m-{}", std::process::id()));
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
        run(&dir, &["import", name, &out]);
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
            let swapped = Command::new(env!("CARGO_BIN_EXE_ff"))
                .current_dir(&dir)
                .env("PATH", "")
                .args(["import", "swapped.webm", "wrong.mp4", "mute"])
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
            run(&dir, &["import", "gap.webm", "gap.mp4"]);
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
            run(&dir, &["import", "gap.webm", "mute.mp4", "mute"]);
        }
        let json = String::from_utf8(run(&dir, &["probe", &out])).unwrap();
        assert!(
            json.contains("mp4a") && json.contains("avc1") && json.contains("1000"),
            "{json}"
        );
    }
    fs::remove_dir_all(dir).unwrap();
}
