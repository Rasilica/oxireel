use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const SIDE: usize = 64;
const FRAME: usize = SIDE * SIDE * 3 / 2;
const FRAMES: usize = 125;

fn setup(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ff6-{name}-{}", std::process::id()));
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
    ff::encode::encode(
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
    Command::new(env!("CARGO_BIN_EXE_ff"))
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

fn decoded(path: PathBuf) -> Vec<u8> {
    let mut raw = vec![];
    ff::decode::decode(fs::File::open(path).unwrap(), &mut raw, 0).unwrap();
    raw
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
fn copy_preserves_decoded_pixels() {
    let dir = setup("copy");
    ok(&dir, &["-i", "i.mp4", "-c", "copy", "o.mp4"]);
    let raw = decoded(dir.join("i.mp4"));
    assert_eq!(raw.len(), FRAMES * FRAME);
    assert_eq!(decoded(dir.join("o.mp4")), raw);
    assert!(
        !run(&dir, &["-i", "i.mp4", "-c", "copy", "o.mp4"])
            .status
            .success()
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn convert_parallel_is_byte_identical() {
    let dir = setup("par");
    ok(&dir, &["convert", "i.mp4", "a.mp4", "qp=30", "preset=fast"]);
    ok(
        &dir,
        &[
            "convert",
            "i.mp4",
            "b.mp4",
            "qp=30",
            "preset=fast",
            "parallel",
        ],
    );
    let a = fs::read(dir.join("a.mp4")).unwrap();
    assert!(!a.is_empty());
    assert_eq!(a, fs::read(dir.join("b.mp4")).unwrap());
    assert_eq!(decoded(dir.join("b.mp4")).len(), FRAMES * FRAME);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn convert_rejects_invalid_options() {
    let dir = setup("bad");
    for bad in [&["qp=52"][..], &["preset=bad"], &["parallel", "parallel"]] {
        let mut args = vec!["convert", "i.mp4", "o.mp4"];
        args.extend_from_slice(bad);
        assert!(!run(&dir, &args).status.success(), "{bad:?} accepted");
        assert!(!dir.join("o.mp4").exists(), "{bad:?} left output");
    }
    fs::remove_dir_all(dir).unwrap();
}
