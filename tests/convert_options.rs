use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const SIDE: usize = 64;
const FRAME: usize = SIDE * SIDE * 3 / 2;
const FRAMES: usize = 125;

fn setup(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oxireel-options-{name}-{}", std::process::id()));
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

fn decoded(path: PathBuf) -> Vec<u8> {
    let mut raw = vec![];
    oxireel::decode::decode(fs::File::open(path).unwrap(), &mut raw, 0).unwrap();
    raw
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
    for bad in [
        &["qp=52"][..],
        &["preset=bad"],
        &["parallel", "parallel"],
        &["bitrate=0"],
        &["bitrate=100", "qp=20"],
    ] {
        let mut args = vec!["convert", "i.mp4", "o.mp4"];
        args.extend_from_slice(bad);
        assert!(!run(&dir, &args).status.success(), "{bad:?} accepted");
        assert!(!dir.join("o.mp4").exists(), "{bad:?} left output");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cabac_selects_the_main_profile() {
    let dir = setup("cabac");
    ok(&dir, &["convert", "i.mp4", "o.mp4", "cabac"]);
    let data = fs::read(dir.join("o.mp4")).unwrap();
    let at = data.windows(4).position(|w| w == b"avcC").unwrap();
    assert_eq!(data[at + 5], 77);
    assert_eq!(decoded(dir.join("o.mp4")).len(), FRAMES * FRAME);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn bitrate_changes_the_size() {
    const NOISE_SIDE: u32 = 256;
    let dir = setup("rate");
    // The small smooth picture already reaches its smallest size, so use noise instead.
    let mut state = 1u32;
    let raw: Vec<u8> = (0..NOISE_SIDE * NOISE_SIDE * 3 / 2 * 25)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            96 + (state >> 26) as u8
        })
        .collect();
    oxireel::encode::encode(
        &raw[..],
        fs::File::create_new(dir.join("noise.mp4")).unwrap(),
        NOISE_SIDE,
        NOISE_SIDE,
        25,
    )
    .unwrap();
    let size = |kbps: &str| {
        let name = format!("{kbps}.mp4");
        let rate = format!("bitrate={kbps}");
        ok(&dir, &["convert", "noise.mp4", &name, &rate]);
        assert_eq!(decoded(dir.join(&name)).len(), raw.len());
        fs::metadata(dir.join(name)).unwrap().len()
    };
    let (low, high) = (size("100"), size("3000"));
    assert!(low * 2 < high, "{low} {high}");
    fs::remove_dir_all(dir).unwrap();
}
