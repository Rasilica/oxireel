use ff::bmp::Image;
use std::{
    ffi::OsStr,
    fs,
    io::Cursor,
    path::PathBuf,
    process::{Command, Output},
};

/// Fresh directory per test, removed on drop (also when an assertion fails).
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ff-bmp-{}-{name}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn entries(&self) -> usize {
        fs::read_dir(&self.0).unwrap().count()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type Rgb = [u8; 3];

const RED: Rgb = [255, 0, 0];
const GREEN: Rgb = [0, 255, 0];
const BLUE: Rgb = [0, 0, 255];
const WHITE: Rgb = [255, 255, 255];
const MIXED: Rgb = [10, 20, 30];
/// Luma 0.57: tells rounding (1) from truncation (0).
const DIM: Rgb = [0, 0, 5];

/// Top row first; the fixture stores them bottom-up.
const PIXELS: [Rgb; 6] = [RED, GREEN, BLUE, WHITE, MIXED, DIM];

/// 3x2 bottom-up 24-bit BMP: 9 pixel bytes plus 3 padding bytes per row.
#[rustfmt::skip]
fn fixture() -> Vec<u8> {
    vec![
        b'B', b'M', 78, 0, 0, 0, 0, 0, 0, 0, 54, 0, 0, 0,
        40, 0, 0, 0, 3, 0, 0, 0, 2, 0, 0, 0, 1, 0, 24, 0,
        0, 0, 0, 0, 24, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        // Bottom row (BGR): WHITE, MIXED, DIM.
        255, 255, 255, 30, 20, 10, 5, 0, 0, 0, 0, 0,
        // Top row (BGR): RED, GREEN, BLUE.
        0, 0, 255, 0, 255, 0, 255, 0, 0, 0, 0, 0,
    ]
}

fn patched(offset: usize, bytes: &[u8]) -> Vec<u8> {
    let mut bmp = fixture();
    bmp[offset..offset + bytes.len()].copy_from_slice(bytes);
    bmp
}

/// Decodes independently of the library: width, height and RGB pixels, top row first.
fn decode(bmp: &[u8]) -> (u32, u32, Vec<Rgb>) {
    let u16_at = |at: usize| u16::from_le_bytes(bmp[at..at + 2].try_into().unwrap());
    let u32_at = |at: usize| u32::from_le_bytes(bmp[at..at + 4].try_into().unwrap());
    assert_eq!(&bmp[..2], b"BM");
    assert_eq!(u32_at(2) as usize, bmp.len());
    assert_eq!(u32_at(14), 40);
    assert_eq!((u16_at(26), u16_at(28), u32_at(30)), (1, 24, 0));
    let (width, height) = (u32_at(18), u32_at(22) as i32);
    let rows = height.unsigned_abs();
    let start = u32_at(10) as usize;
    let stride = (width as usize * 3).next_multiple_of(4);
    assert_eq!(bmp.len(), start + stride * rows as usize);
    let mut pixels = Vec::new();
    for y in 0..rows {
        let row = if height > 0 { rows - 1 - y } else { y };
        let row = &bmp[start + stride * row as usize..][..width as usize * 3];
        pixels.extend(row.as_chunks::<3>().0.iter().map(|p| [p[2], p[1], p[0]]));
    }
    (width, rows, pixels)
}

fn encode(image: &Image) -> Vec<u8> {
    let mut bytes = Vec::new();
    image.write(&mut bytes).unwrap();
    bytes
}

fn run(args: &[&OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ff"))
        .args(args)
        .output()
        .unwrap()
}

fn resize(input: impl AsRef<OsStr>, output: impl AsRef<OsStr>, w: &str, h: &str) -> Output {
    run(&[
        "resize".as_ref(),
        input.as_ref(),
        output.as_ref(),
        w.as_ref(),
        h.as_ref(),
    ])
}

fn grayscale(input: impl AsRef<OsStr>, output: impl AsRef<OsStr>) -> Output {
    run(&["grayscale".as_ref(), input.as_ref(), output.as_ref()])
}

fn assert_succeeded(out: &Output) {
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
}

/// Exit code 1 (not a panic's 101), a diagnostic on stderr and nothing on stdout.
fn assert_failed(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(!out.stderr.is_empty(), "{out:?}");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn library_round_trips_and_leaves_the_source_unchanged() {
    let image = Image::read(Cursor::new(fixture())).unwrap();
    let gray = image.grayscale();
    let small = image.resize(1, 1).unwrap();
    assert_eq!(decode(&encode(&image)), (3, 2, PIXELS.to_vec()));
    assert_eq!(decode(&encode(&small)), (1, 1, vec![RED]));
    assert_eq!(decode(&encode(&gray)).2[0], [76; 3]);
}

#[test]
fn honours_the_pixel_data_offset() {
    let mut gapped = patched(10, &[58]);
    gapped.splice(54..54, [0xAA; 4]);
    gapped[2] = 82;
    let image = Image::read(Cursor::new(gapped)).unwrap();
    assert_eq!(decode(&encode(&image)), (3, 2, PIXELS.to_vec()));
}

#[test]
fn resizes_with_floored_nearest_neighbour() {
    let dir = Dir::new("resize");
    let input = dir.file("in.bmp", &fixture());
    // x picks 0,0,1,2 and y picks 0,0,1.
    #[rustfmt::skip]
    let up = vec![
        RED, RED, GREEN, BLUE,
        RED, RED, GREEN, BLUE,
        WHITE, WHITE, MIXED, DIM,
    ];
    for (w, h, expected) in [(4, 3, up), (2, 1, vec![RED, GREEN])] {
        let output = dir.0.join(format!("{w}x{h}.bmp"));
        assert_succeeded(&resize(&input, &output, &w.to_string(), &h.to_string()));
        assert_eq!(decode(&fs::read(output).unwrap()), (w, h, expected));
    }
    assert_eq!(fs::read(input).unwrap(), fixture());
}

#[test]
fn converts_to_rounded_luma() {
    let dir = Dir::new("grayscale");
    let input = dir.file("in.bmp", &fixture());
    let output = dir.0.join("out.bmp");
    assert_succeeded(&grayscale(&input, &output));
    let expected = [76, 150, 29, 255, 18, 1].map(|luma| [luma; 3]).to_vec();
    assert_eq!(decode(&fs::read(output).unwrap()), (3, 2, expected));
    assert_eq!(fs::read(input).unwrap(), fixture());
}

#[test]
fn never_overwrites_an_existing_file() {
    let dir = Dir::new("existing");
    let input = dir.file("in.bmp", &fixture());
    let other = dir.file("other.bmp", b"keep me");
    for output in [&other, &input] {
        assert_failed(&resize(&input, output, "1", "1"));
        assert_failed(&grayscale(&input, output));
    }
    assert_eq!(fs::read(other).unwrap(), b"keep me");
    assert_eq!(fs::read(input).unwrap(), fixture());
}

#[test]
fn rejects_corrupt_or_unsupported_input_without_leaving_output() {
    let dir = Dir::new("corrupt");
    let output = dir.0.join("out.bmp");
    let huge = [0xff, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff, 0x7f];
    let cases = [
        ("empty", Vec::new()),
        ("magic", patched(0, b"XX")),
        ("short header", fixture()[..30].to_vec()),
        ("short pixels", fixture()[..74].to_vec()),
        ("offset past end", patched(10, &1000u32.to_le_bytes())),
        ("v5 header", patched(14, &[124])),
        ("32 bit", patched(28, &[32])),
        ("compressed", patched(30, &[1])),
        ("zero width", patched(18, &[0])),
        ("zero height", patched(22, &[0])),
        ("negative width", patched(18, &(-3i32).to_le_bytes())),
        ("huge", patched(18, &huge)),
    ];
    for (name, bytes) in cases {
        let input = dir.file("in.bmp", &bytes);
        assert_failed(&grayscale(&input, &output));
        assert_failed(&resize(&input, &output, "1", "1"));
        assert_eq!(dir.entries(), 1, "{name}");
    }
    fs::remove_file(dir.0.join("in.bmp")).unwrap();
    assert_failed(&grayscale(dir.0.join("in.bmp"), &output));
    assert_eq!(dir.entries(), 0);
}

#[test]
fn rejects_bad_arguments_without_leaving_output() {
    let dir = Dir::new("arguments");
    let input = dir.file("in.bmp", &fixture());
    let output = dir.0.join("out.bmp");
    let too_big = "4294967296";
    for bad in [
        "", "+1", "-1", " 1", "1 ", "1.0", "0x1", "1e3", "١", too_big,
    ] {
        for (w, h) in [(bad, "1"), ("1", bad)] {
            let stderr = assert_failed(&resize(&input, &output, w, h));
            assert!(stderr.contains("usage"), "{bad:?}: {stderr}");
        }
    }
    // Well-formed numbers that cannot make an image.
    let max = u32::MAX.to_string();
    for (w, h) in [("0", "1"), ("1", "0"), (max.as_str(), max.as_str())] {
        assert_failed(&resize(&input, &output, w, h));
    }
    let (i, o) = (input.as_os_str(), output.as_os_str());
    let [shrink, gray, one] = ["resize", "grayscale", "1"].map(OsStr::new);
    for args in [
        &[shrink, i, o, one][..],
        &[shrink, i, o, one, one, one],
        &[gray, i],
        &[gray, i, o, one],
    ] {
        assert!(assert_failed(&run(args)).contains("usage"));
    }
    assert_eq!(dir.entries(), 1);
}
