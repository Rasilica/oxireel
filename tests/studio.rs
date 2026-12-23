use std::{fs, io::Cursor, process::Command};
#[test]
fn timed_overlay() {
    let dir = std::env::temp_dir().join(format!("ff-layer-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut video = Cursor::new(Vec::new());
    let mut black = vec![128; 64 * 64 * 3 / 2];
    black[..4096].fill(16);
    ff::encode::encode(&black.repeat(25)[..], &mut video, 64, 64, 25).unwrap();
    fs::write(dir.join("in.mp4"), video.into_inner()).unwrap();
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 255, 255, 128]))
        .save(dir.join("a.png"))
        .unwrap();
    let run = |end: &str| {
        Command::new(env!("CARGO_BIN_EXE_ff"))
            .current_dir(&dir)
            .env("PATH", "")
            .args([
                "overlay", "in.mp4", "a.png", "out.mp4", "8", "8", "16", "100", "400", end,
            ])
            .output()
            .unwrap()
    };
    assert!(!run("400").status.success());
    assert!(!dir.join("out.mp4").exists());
    let pipe = Command::new(env!("CARGO_BIN_EXE_ff"))
        .current_dir(&dir)
        .env("PATH", "")
        .args(["y4m", "in.mp4"])
        .output()
        .unwrap();
    assert!(pipe.status.success());
    let header = b"YUV4MPEG2 W64 H64 F25:1 Ip A0:0 C420mpeg2\n";
    assert!(pipe.stdout.starts_with(header));
    assert_eq!(pipe.stdout.len(), header.len() + 25 * (6144 + 6));
    let result = run("800");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!run("800").status.success());
    let mut raw = Vec::new();
    ff::decode::decode(fs::File::open(dir.join("out.mp4")).unwrap(), &mut raw, 0).unwrap();
    let logo = |x| ff::studio::Logo::new(&dir.join("a.png"), (x, 8), 16, 100, 0..1000).unwrap();
    let input = dir.join("in.mp4");
    let output = dir.join("layers.mp4");
    let mut project = ff::studio::Project::default()
        .with_layer(logo(1))
        .with_layer(logo(33));
    assert!(
        project
            .export(&input, &output, |n, _| if n == 2 {
                Err(std::io::Error::other("cancel"))
            } else {
                Ok(())
            })
            .is_err()
    );
    assert!(!output.exists());
    let mut last = 0;
    project
        .export(&input, &output, |n, _| {
            last = n;
            Ok(())
        })
        .unwrap();
    assert_eq!(last, 25);
    let mut layered = Vec::new();
    ff::decode::decode(fs::File::open(output).unwrap(), &mut layered, 0).unwrap();
    for x in [8, 40] {
        assert!(layered[16 * 64 + x].abs_diff(126) < 12)
    }
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(raw.len(), 25 * 6144);
    for (i, f) in raw.chunks(6144).enumerate() {
        let expected = if (10..20).contains(&i) { 126 } else { 16 };
        assert!(f[20 * 64 + 20].abs_diff(expected) < 12, "frame {i}");
        assert!(f[32 * 64 + 32] < 30);
    }
}
