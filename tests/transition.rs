use std::{fs, process::Command};
#[test]
fn effects_replace_the_first_clip() {
    let dir = std::env::temp_dir().join(format!("oxireel-transition-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    for (name, y) in [("a.mp4", 16), ("b.mp4", 235)] {
        let mut f = vec![128; 1536];
        f[..1024].fill(y);
        oxireel::encode::encode(
            &f.repeat(25)[..],
            fs::File::create_new(dir.join(name)).unwrap(),
            32,
            32,
            25,
        )
        .unwrap();
    }
    let run = |args: &[&str]| {
        let o = Command::new(env!("CARGO_BIN_EXE_oxireel"))
            .current_dir(&dir)
            .env("PATH", "")
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&o.stderr)
        );
    };
    for effect in ["fade", "wipeleft", "slideright"] {
        let name = format!("{effect}.mp4");
        run(&["transition", "a.mp4", "b.mp4", &name, "200", effect]);
        let mut raw = vec![];
        oxireel::decode::decode(fs::File::open(dir.join(name)).unwrap(), &mut raw, 0).unwrap();
        assert_eq!(raw.len(), 45 * 1536);
        assert!(raw[19 * 1536] < 25 && raw[25 * 1536] > 225);
        let avg = raw[22 * 1536..22 * 1536 + 1024]
            .iter()
            .map(|&x| u32::from(x))
            .sum::<u32>()
            / 1024;
        assert!((100..150).contains(&avg), "{effect}: {avg}");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "requires ffmpeg with libx264 and AAC"]
fn sound_overlaps_with_the_pictures() {
    let dir = std::env::temp_dir().join(format!("oxireel-transition-av-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let run = |tool: &str, args: &[&str]| {
        let result = Command::new(tool)
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    run(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=96x64:rate=25:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=d=1",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "a.mp4",
        ],
    );
    let oxireel = env!("CARGO_BIN_EXE_oxireel");
    run(
        oxireel,
        &["transition", "a.mp4", "a.mp4", "o.mp4", "200", "fade"],
    );
    run(oxireel, &["decode-audio", "o.mp4", "o.pcm"]);
    let pcm = fs::metadata(dir.join("o.pcm")).unwrap().len();
    assert_eq!(pcm, 1800 * 48 * 4);
    fs::remove_dir_all(dir).unwrap();
}
