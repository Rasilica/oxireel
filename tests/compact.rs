use std::{fs, process::Command};

#[test]
fn compact_keyframes_and_limits() {
    check(false);
    check(true);
}

fn check(moving: bool) {
    let dir = std::env::temp_dir().join(format!("ff-compact-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let input = dir.join("in.mp4");
    let output = dir.join("out.mp4");
    let mut pixels = vec![110; 64 * 64 * 3 / 2 * 101];
    if moving {
        for (i, frame) in pixels
            .as_chunks_mut::<{ 64 * 64 * 3 / 2 }>()
            .0
            .iter_mut()
            .enumerate()
        {
            frame[..64 * 64].fill(if (i / 25) % 2 == 0 { 110 } else { 180 });
        }
    }
    ff::encode::encode(
        &pixels[..],
        fs::File::create_new(&input).unwrap(),
        64,
        64,
        25,
    )
    .unwrap();
    let run = |q| {
        Command::new(env!("CARGO_BIN_EXE_ff"))
            .env("PATH", "")
            .arg("crf")
            .arg(&input)
            .arg(&output)
            .args([q, "compact"])
            .output()
            .unwrap()
    };
    assert!(!run("52").status.success());
    assert!(!output.exists());
    let result = run("23");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let data = fs::read(&output).unwrap();
    let pos = data.windows(4).rposition(|w| w == b"stss").unwrap();
    let expected: &[u32] = if moving {
        &[5, 1, 26, 51, 76, 101]
    } else {
        &[2, 1, 101]
    };
    for (word, value) in data[pos + 8..pos + 8 + expected.len() * 4]
        .as_chunks::<4>()
        .0
        .iter()
        .zip(expected)
    {
        assert_eq!(*word, value.to_be_bytes());
    }
    let mut raw = Vec::new();
    ff::decode::decode(fs::File::open(output).unwrap(), &mut raw, 0).unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(raw.len(), 64 * 64 * 3 / 2 * 101);
}
