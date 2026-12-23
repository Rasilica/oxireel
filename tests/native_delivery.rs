use std::{fs, io::Cursor, process::Command};
#[test]
fn native_tools_without_path() {
    let dir = std::env::temp_dir().join(format!("ff-native4-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    for (name, y) in [("a.mp4", 16), ("b.mp4", 235)] {
        let mut f = vec![128; 1536];
        f[..1024].fill(y);
        ff::encode::encode(
            &f.repeat(25)[..],
            fs::File::create_new(dir.join(name)).unwrap(),
            32,
            32,
            25,
        )
        .unwrap();
    }
    let run = |args: &[&str]| {
        let o = Command::new(env!("CARGO_BIN_EXE_ff"))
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
        o.stdout
    };
    for op in ["transcode", "hflip", "invert-video", "edit"] {
        let name = format!("{op}.mp4");
        let mut args = vec![op, "a.mp4", &name];
        if op == "edit" {
            args.extend(["0", "400", "32", "32"])
        }
        if op == "invert-video" {
            args.push("25")
        }
        run(&args);
    }
    for effect in ["fade", "wipeleft", "slideright"] {
        let name = format!("{effect}.mp4");
        run(&["transition", "a.mp4", "b.mp4", &name, "200", effect]);
        let mut raw = vec![];
        ff::decode::decode(fs::File::open(dir.join(name)).unwrap(), &mut raw, 0).unwrap();
        assert_eq!(raw.len(), 45 * 1536);
        assert!(raw[19 * 1536] < 25 && raw[25 * 1536] > 225);
        let avg = raw[22 * 1536..22 * 1536 + 1024]
            .iter()
            .map(|&x| u32::from(x))
            .sum::<u32>()
            / 1024;
        assert!((100..150).contains(&avg), "{effect}: {avg}");
    }
    #[cfg(feature = "webm")]
    {
        run(&["webm", "a.mp4", "silent.webm"]);
        let webm = fs::read(dir.join("silent.webm")).unwrap();
        assert!(
            webm.windows(8).any(|b| b == 1000f64.to_be_bytes()),
            "missing duration"
        );
    }
    let bytes = run(&["stream", "a.mp4"]);
    let longer = run(&["stream", "fade.mp4"]);
    assert!(
        longer.windows(4).filter(|v| *v == b"moof").count() >= 2,
        "stream needs short fragments"
    );
    let mut flat = Cursor::new(vec![]);
    ff::mp4::flatten(Cursor::new(bytes), &mut flat).unwrap();
    assert_eq!(
        ff::mp4::probe(Cursor::new(flat.into_inner()))
            .unwrap()
            .duration_ms,
        1000
    );
    fs::remove_dir_all(dir).unwrap();
}
