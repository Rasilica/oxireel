use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn packets(path: &Path, track: &str) -> Vec<String> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-i"])
        .arg(path)
        .args(["-map", track, "-c", "copy", "-f", "framehash", "-"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| l.starts_with("0,"))
        .map(|l| l.split(',').nth(5).unwrap().trim().to_owned())
        .collect()
}
#[test]
#[ignore = "requires FFmpeg with libx264 and AAC"]
fn native_vod_keeps_b_frames_and_aac() {
    let dir = std::env::temp_dir().join(format!("oxireel-vod-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let input = dir.join("in.mp4");
    assert!(
        Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=96x64:rate=25:duration=5",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=5:sample_rate=48000",
                "-c:v",
                "libx264",
                "-g",
                "50",
                "-sc_threshold",
                "0",
                "-bf",
                "2",
                "-c:a",
                "aac"
            ])
            .arg(&input)
            .status()
            .unwrap()
            .success()
    );
    for op in ["hls", "dash"] {
        assert!(
            Command::new(env!("CARGO_BIN_EXE_oxireel"))
                .env("PATH", "")
                .arg(op)
                .arg(&input)
                .arg(dir.join(op))
                .status()
                .unwrap()
                .success()
        );
    }
    let mpd = fs::read_to_string(dir.join("dash/index.mpd")).unwrap();
    assert_eq!(mpd.matches("<S t=").count(), 6);
    for (kind, track) in [("video", "0:v:0"), ("audio", "0:a:0")] {
        let source = packets(&input, track);
        if kind == "video" {
            assert_eq!(source.len(), 125)
        } else {
            assert!(source.len() >= 235)
        }
        assert_eq!(packets(&dir.join("hls/index.m3u8"), track), source);
        let mut bytes = fs::read(dir.join(format!("dash/{kind}-init.mp4"))).unwrap();
        for i in 1..=3 {
            bytes.extend(fs::read(dir.join(format!("dash/{kind}-{i}.m4s"))).unwrap())
        }
        let path = dir.join(format!("{kind}.mp4"));
        fs::write(&path, bytes).unwrap();
        assert_eq!(packets(&path, track), source);
    }
    fs::remove_dir_all(dir).unwrap();
}

const SIDE: usize = 64;
const FRAME: usize = SIDE * SIDE * 3 / 2;
const FRAMES: usize = 125;

fn setup(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oxireel-vod-{name}-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    // Luma shifts every frame so no two frames match.
    let raw: Vec<u8> = (0..FRAMES)
        .flat_map(|i| {
            (0..FRAME).map(move |p| {
                if p < SIDE * SIDE {
                    ((p % SIDE) * 2 + (p / SIDE) + i * 5) as u8
                } else {
                    (96 + i % 64) as u8
                }
            })
        })
        .collect();
    oxireel::encode::encode(
        &raw[..],
        fs::File::create_new(dir.join("i.mp4")).unwrap(),
        SIDE as u32,
        SIDE as u32,
        25,
    )
    .unwrap();
    dir
}

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oxireel"))
        .current_dir(dir)
        .env("PATH", "")
        .args(args)
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) {
    let o = run(dir, args);
    assert!(
        o.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

fn count_ext(dir: &Path, ext: &str) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|x| x == ext)
        })
        .count()
}

#[test]
fn hls_and_dash_package_without_overwrite() {
    let dir = setup("pkg");
    for (cmd, manifest, marker) in [
        ("hls", "index.m3u8", ["#EXT-X-MAP", "#EXT-X-ENDLIST"]),
        ("dash", "index.mpd", ["<MPD", "SegmentTemplate"]),
    ] {
        ok(&dir, &[cmd, "i.mp4", cmd]);
        let out = dir.join(cmd);
        let text = fs::read_to_string(out.join(manifest)).unwrap();
        for m in marker {
            assert!(text.contains(m), "{cmd} manifest lacks {m}");
        }
        assert!(count_ext(&out, "m4s") > 0, "{cmd} wrote no m4s segments");

        if cmd == "hls" {
            let init = fs::read(out.join("init.mp4")).unwrap();
            for (name, offset) in [(b"mvhd", 16), (b"tkhd", 20)] {
                let at = init.windows(4).position(|w| w == name).unwrap() + 4 + offset;
                assert_eq!(&init[at..at + 4], &[0; 4]);
            }
        }
        let before = fs::read(out.join(manifest)).unwrap();
        assert!(!run(&dir, &[cmd, "i.mp4", cmd]).status.success());
        assert_eq!(fs::read(out.join(manifest)).unwrap(), before);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn flatten_joins_hls_fragments() {
    let dir = setup("flat");
    ok(&dir, &["hls", "i.mp4", "hls"]);
    let mut bytes = fs::read(dir.join("hls/init.mp4")).unwrap();
    for i in 1..=count_ext(&dir.join("hls"), "m4s") {
        bytes.extend(fs::read(dir.join(format!("hls/segment-{i}.m4s"))).unwrap());
    }
    fs::write(dir.join("fragmented.mp4"), bytes).unwrap();
    ok(&dir, &["flatten", "fragmented.mp4", "flat.mp4"]);
    for name in ["i", "flat"] {
        let (input, output) = (format!("{name}.mp4"), format!("{name}.yuv"));
        ok(&dir, &["decode", &input, &output, "0"]);
    }
    let raw = fs::read(dir.join("i.yuv")).unwrap();
    assert_eq!(raw.len(), FRAMES * FRAME);
    assert!(raw == fs::read(dir.join("flat.yuv")).unwrap());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn invalid_input_leaves_no_directory() {
    let dir = setup("bad");
    fs::write(dir.join("bad.mp4"), b"not an mp4").unwrap();
    for (cmd, input) in [("hls", "bad.mp4"), ("dash", "bad.mp4"), ("hls", ".")] {
        assert!(!run(&dir, &[cmd, input, "out"]).status.success());
        assert!(!dir.join("out").exists());
    }
    fs::remove_dir_all(dir).unwrap();
}
