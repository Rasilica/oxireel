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
        let path = std::env::temp_dir().join(format!("ff-trim-{}-{name}", std::process::id()));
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

fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut bytes = id.to_vec();
    bytes.extend((body.len() as u32).to_le_bytes());
    bytes.extend(body);
    bytes.resize(bytes.len() + body.len() % 2, 0);
    bytes
}

/// Six stereo frames at 1500 Hz (1.5 frames per ms), so frame `n` is bytes `4n..4n + 4`.
fn samples() -> Vec<u8> {
    (0..24).collect()
}

fn wav() -> Vec<u8> {
    let fmt = b"\x01\0\x02\0\xdc\x05\0\0\x70\x17\0\0\x04\0\x10\0";
    let body = [
        b"WAVE".to_vec(),
        chunk(b"JUNK", b"x"),
        chunk(b"fmt ", fmt),
        chunk(b"data", &samples()),
        chunk(b"LIST", b"tail"),
    ]
    .concat();
    chunk(b"RIFF", &body)
}

fn data(wav: &[u8]) -> &[u8] {
    let mut offset = 12;
    loop {
        let size = u32::from_le_bytes(wav[offset + 4..offset + 8].try_into().unwrap()) as usize;
        if &wav[offset..offset + 4] == b"data" {
            return &wav[offset + 8..offset + 8 + size];
        }
        offset += 8 + size + size % 2;
    }
}

fn run(args: &[&OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ff"))
        .args(args)
        .output()
        .unwrap()
}

fn trim(input: impl AsRef<OsStr>, output: impl AsRef<OsStr>, start: &str, end: &str) -> Output {
    run(&[
        "trim".as_ref(),
        input.as_ref(),
        output.as_ref(),
        start.as_ref(),
        end.as_ref(),
    ])
}

/// Exit code 1 (not a panic's 101), a diagnostic on stderr and nothing on stdout.
fn assert_failed(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(!out.stderr.is_empty(), "{out:?}");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn writes_exactly_the_floored_half_open_range() {
    let dir = Dir::new("success");
    let input = dir.file("in.wav", &wav());
    // (start_ms, end_ms, first frame, end frame); the last case ends exactly at EOF.
    for (start, end, first, last) in [("1", "3", 1, 4), ("0", "1", 0, 1), ("000", "4", 0, 6)] {
        let output = dir.0.join(format!("{start}-{end}.wav"));
        let out = trim(&input, &output, start, end);
        assert!(out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        let written = fs::read(output).unwrap();
        assert_eq!(data(&written), &samples()[4 * first..4 * last]);
        let info = ff::probe(Cursor::new(&written)).unwrap();
        assert_eq!(
            (info.sample_rate.get(), info.channels, info.frames as usize),
            (1500, 2, last - first)
        );
    }
    assert_eq!(fs::read(input).unwrap(), wav());
}

#[test]
fn never_overwrites_an_existing_file() {
    let dir = Dir::new("existing");
    let input = dir.file("in.wav", &wav());
    let other = dir.file("other.wav", b"keep me");
    assert_failed(&trim(&input, &other, "0", "4"));
    assert_failed(&trim(&input, &input, "0", "4"));
    // A failing range must not remove a file that this run did not create.
    assert_failed(&trim(&input, &other, "4", "0"));
    assert_eq!(fs::read(other).unwrap(), b"keep me");
    assert_eq!(fs::read(input).unwrap(), wav());
}

#[test]
fn removes_its_output_when_the_range_is_rejected() {
    let dir = Dir::new("range");
    let input = dir.file("in.wav", &wav());
    let output = dir.0.join("out.wav");
    let max = u64::MAX.to_string();
    for (start, end) in [
        ("1", "1"),
        ("3", "1"),
        ("0", "0"),
        ("0", "5"),
        ("4", "5"),
        ("0", max.as_str()),
        (max.as_str(), max.as_str()),
    ] {
        assert_failed(&trim(&input, &output, start, end));
        assert_eq!(dir.entries(), 1, "{start}..{end}");
    }
}

#[test]
fn rejects_a_range_that_floors_to_no_frames() {
    let dir = Dir::new("floored-empty");
    let mut slow = wav();
    let fmt = slow.windows(4).position(|w| w == b"fmt ").unwrap();
    // 500 Hz: both 0 ms and 1 ms floor to frame 0.
    slow[fmt + 12..fmt + 16].copy_from_slice(&500u32.to_le_bytes());
    slow[fmt + 16..fmt + 20].copy_from_slice(&2000u32.to_le_bytes());
    let input = dir.file("in.wav", &slow);
    assert_failed(&trim(&input, dir.0.join("out.wav"), "0", "1"));
    assert_eq!(dir.entries(), 1);
}

#[test]
fn rejects_malformed_input_without_leaving_output() {
    let dir = Dir::new("malformed");
    let valid = wav();
    let mut eight_bit = valid.clone();
    // The bits-per-sample field sits just before the data chunk id.
    let bits = eight_bit.windows(4).position(|w| w == b"data").unwrap() - 2;
    eight_bit[bits] = 8;
    let output = dir.0.join("out.wav");
    for bytes in [&b""[..], b"not a wav", &valid[..60], &eight_bit] {
        let input = dir.file("in.wav", bytes);
        assert_failed(&trim(&input, &output, "0", "1"));
        assert_eq!(dir.entries(), 1);
    }
    fs::remove_file(dir.0.join("in.wav")).unwrap();
    assert_failed(&trim(dir.0.join("in.wav"), &output, "0", "1"));
    assert_eq!(dir.entries(), 0);
}

#[test]
fn rejects_invalid_arguments_before_touching_files() {
    let dir = Dir::new("arguments");
    let input = dir.file("in.wav", &wav());
    let output = dir.0.join("out.wav");
    let too_big = "18446744073709551616";
    for bad in [
        "", "+1", "-1", " 1", "1 ", "1.0", "0x1", "1e3", "١", too_big,
    ] {
        for (start, end) in [(bad, "4"), ("0", bad)] {
            let stderr = assert_failed(&trim(&input, &output, start, end));
            assert!(stderr.contains("usage"), "{bad:?}: {stderr}");
        }
    }
    let (i, o) = (input.as_os_str(), output.as_os_str());
    let [command, zero, one] = ["trim", "0", "1"].map(OsStr::new);
    for args in [
        &[command][..],
        &[command, i, o, zero],
        &[command, i, o, zero, one, one],
    ] {
        assert!(assert_failed(&run(args)).contains("usage"));
    }
    assert_eq!(dir.entries(), 1);
}

/// The path must reach the filesystem rather than fail argument handling.
#[cfg(unix)]
#[test]
fn accepts_non_unicode_path_arguments() {
    use std::os::unix::ffi::OsStrExt;
    let dir = Dir::new("non-unicode-arg");
    let input = dir.0.join(OsStr::from_bytes(b"missing-\xff.wav"));
    let stderr = assert_failed(&trim(input, dir.0.join("out.wav"), "0", "1"));
    assert!(!stderr.contains("usage"), "{stderr}");
    assert_eq!(dir.entries(), 0);
}

/// macOS filesystems refuse to create non-UTF-8 names, so the full round trip runs elsewhere.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn trims_between_non_unicode_paths() {
    use std::os::unix::ffi::OsStrExt;
    let dir = Dir::new("non-unicode-file");
    let input = dir.0.join(OsStr::from_bytes(b"in-\xff.wav"));
    let output = dir.0.join(OsStr::from_bytes(b"out-\xfe.wav"));
    fs::write(&input, wav()).unwrap();
    let out = trim(&input, &output, "1", "3");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(data(&fs::read(output).unwrap()), &samples()[4..16]);
}
