use std::{fs, process::Command};
#[test]
fn filters_and_compatibility() {
    let dir = std::env::temp_dir().join(format!("ff5-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_ff"))
            .current_dir(&dir)
            .env("PATH", "")
            .args(args)
            .output()
            .unwrap()
    };
    let mut frame = vec![90; 1536];
    frame[..1024].fill(32);
    ff::encode::encode(
        &frame.repeat(10)[..],
        fs::File::create_new(dir.join("i.mp4")).unwrap(),
        32,
        32,
        25,
    )
    .unwrap();
    for bad in [
        "",
        "negate,",
        "scale=0",
        "negate@300-200",
        "movie=/etc/passwd",
    ] {
        assert!(!run(&["-i", "i.mp4", "-vf", bad, "o.mp4"]).status.success());
        assert!(!dir.join("o.mp4").exists());
    }
    for n in ["1", "4"] {
        let name = format!("{n}.mp4");
        let o = run(&[
            "-i",
            "i.mp4",
            "-vf",
            "negate@80-200,hflip,format=gray",
            "-threads",
            n,
            "-an",
            "-c:v",
            "h264",
            &name,
        ]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let mut raw = vec![];
        ff::decode::decode(fs::File::open(dir.join(&name)).unwrap(), &mut raw, 0).unwrap();
        assert_eq!(raw.len(), 15360);
        for (i, f) in raw.as_chunks::<1536>().0.iter().enumerate() {
            assert_eq!(f[0] > 160, (2..5).contains(&i));
            assert!(f[1024].abs_diff(128) < 5);
        }
        assert!(!run(&["-i", "i.mp4", &name]).status.success());
    }
    assert_eq!(
        fs::read(dir.join("1.mp4")).unwrap(),
        fs::read(dir.join("4.mp4")).unwrap()
    );
    fs::remove_dir_all(dir).unwrap();
}
