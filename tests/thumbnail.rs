//! CLI thumbnail coverage with native fixtures and no external executables.
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let dir = loop {
            let path = std::env::temp_dir().join(format!(
                "oxireel-thumbnail-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create {}: {e}", path.display()),
            }
        };
        let fixture = Self(dir);
        // Four frames at 2 fps produce a two-second, 66x50 video.
        fs::write(fixture.0.join("in.yuv"), vec![128; 66 * 50 * 3 / 2 * 4]).unwrap();
        fixture.ok(&["encode", "in.yuv", "in.mp4", "66", "50", "2"]);
        fixture
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_oxireel"))
            .current_dir(&self.0)
            .env("PATH", "")
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) {
        let result = self.run(args);
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn png_default_and_rounded_scaled_dimensions() {
    let fixture = Fixture::new();
    fixture.ok(&["thumbnail", "in.mp4", "default.png", "0"]);
    fixture.ok(&["thumbnail", "in.mp4", "scaled.png", "1500", "17"]);
    fixture.ok(&["thumbnail", "in.mp4", "rounded-down.png", "500", "16"]);
    for (name, dimensions) in [
        ("default.png", (66, 50)),
        ("scaled.png", (17, 13)),
        ("rounded-down.png", (16, 12)),
    ] {
        let data = fs::read(fixture.0.join(name)).unwrap();
        assert_eq!(&data[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&data[12..16], b"IHDR");
        assert_eq!(
            (
                u32::from_be_bytes(data[16..20].try_into().unwrap()),
                u32::from_be_bytes(data[20..24].try_into().unwrap())
            ),
            dimensions
        );
    }
}

fn jpeg_dimensions(data: &[u8]) -> (u32, u32) {
    assert!(data.starts_with(&[0xff, 0xd8]));
    let mut offset = 2;
    while offset < data.len() {
        assert_eq!(data[offset], 0xff, "invalid JPEG marker");
        while data[offset] == 0xff {
            offset += 1;
        }
        let marker = data[offset];
        offset += 1;
        assert!(
            marker != 0xda && marker != 0xd9,
            "JPEG missing frame header"
        );
        let length = usize::from(u16::from_be_bytes([data[offset], data[offset + 1]]));
        assert!(
            length >= 2 && offset + length <= data.len(),
            "invalid JPEG segment"
        );
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            assert!(length >= 7, "short JPEG frame header");
            let height = u16::from_be_bytes([data[offset + 3], data[offset + 4]]);
            let width = u16::from_be_bytes([data[offset + 5], data[offset + 6]]);
            return (u32::from(width), u32::from(height));
        }
        offset += length;
    }
    panic!("JPEG missing frame header");
}

fn webp_dimensions(data: &[u8]) -> (u32, u32) {
    assert_eq!(&data[..4], b"RIFF");
    assert_eq!(&data[8..12], b"WEBP");
    match &data[12..16] {
        b"VP8L" => {
            assert_eq!(data[20], 0x2f);
            let bits = u32::from_le_bytes(data[21..25].try_into().unwrap());
            ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
        }
        b"VP8 " => {
            assert_eq!(&data[23..26], &[0x9d, 0x01, 0x2a]);
            let width = u16::from_le_bytes(data[26..28].try_into().unwrap()) & 0x3fff;
            let height = u16::from_le_bytes(data[28..30].try_into().unwrap()) & 0x3fff;
            (u32::from(width), u32::from(height))
        }
        b"VP8X" => {
            let width = u32::from_le_bytes([data[24], data[25], data[26], 0]) + 1;
            let height = u32::from_le_bytes([data[27], data[28], data[29], 0]) + 1;
            (width, height)
        }
        other => panic!("unexpected WebP chunk {other:?}"),
    }
}

#[test]
fn jpeg_webp_and_gif_have_correct_signatures_and_dimensions() {
    let fixture = Fixture::new();
    for name in ["still.jpg", "still.jpeg", "still.webp", "still.gif"] {
        fixture.ok(&["thumbnail", "in.mp4", name, "1999", "17"]);
        let data = fs::read(fixture.0.join(name)).unwrap();
        let dimensions = if name.ends_with(".jpg") || name.ends_with(".jpeg") {
            jpeg_dimensions(&data)
        } else if name.ends_with(".webp") {
            webp_dimensions(&data)
        } else {
            assert!(data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a"));
            (
                u32::from(u16::from_le_bytes(data[6..8].try_into().unwrap())),
                u32::from(u16::from_le_bytes(data[8..10].try_into().unwrap())),
            )
        };
        assert_eq!(dimensions, (17, 13), "{name}");
    }
}

#[test]
fn invalid_requests_leave_no_output_and_existing_output_is_preserved() {
    let fixture = Fixture::new();
    for args in [
        &["thumbnail", "in.mp4", "end.png", "2000"][..],
        &["thumbnail", "in.mp4", "zero.png", "0", "0"],
    ] {
        let result = fixture.run(args);
        assert!(!result.status.success(), "{args:?}");
        assert_eq!(fixture.names(), ["in.mp4", "in.yuv"]);
    }
    fs::write(fixture.0.join("existing.png"), b"keep me").unwrap();
    let result = fixture.run(&["thumbnail", "in.mp4", "existing.png", "0"]);
    assert!(!result.status.success());
    assert_eq!(
        fs::read(fixture.0.join("existing.png")).unwrap(),
        b"keep me"
    );
    assert_eq!(fixture.names(), ["existing.png", "in.mp4", "in.yuv"]);
}

#[test]
fn decoding_starts_at_the_nearest_keyframe() {
    let fixture = Fixture::new();
    let frames: Vec<u8> = (0..72)
        .flat_map(|i| [vec![40 + 2 * i; 64 * 64], vec![128; 64 * 64 / 2]].concat())
        .collect();
    fs::write(fixture.0.join("gops.yuv"), frames).unwrap();
    fixture.ok(&["encode", "gops.yuv", "avc.mp4", "64", "64", "4"]);
    fixture.ok(&["compress", "avc.mp4", "hevc.mp4"]);
    for codec in ["avc", "hevc"] {
        let [input, broken] = ["", "-broken"].map(|s| format!("{codec}{s}.mp4"));
        let [intact, early, late] = ["intact", "early", "late"].map(|s| format!("{codec}-{s}.png"));
        fixture.ok(&["thumbnail", &input, &intact, "17900"]);
        let mut data = fs::read(fixture.0.join(&input)).unwrap();
        // The first NAL header follows the box name, its 64-bit size and the NAL length.
        let header = data.windows(4).position(|w| w == b"mdat").unwrap() + 16;
        data[header] |= 0x80;
        fs::write(fixture.0.join(&broken), data).unwrap();
        let result = fixture.run(&["thumbnail", &broken, &early, "0"]);
        assert!(!result.status.success(), "{codec}");
        fixture.ok(&["thumbnail", &broken, &late, "17900"]);
        let read = |name| fs::read(fixture.0.join(name)).unwrap();
        assert_eq!(read(intact), read(late), "{codec}");
    }
}
