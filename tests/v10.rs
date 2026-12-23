use std::{fs, path::Path, process::Command};
#[cfg(unix)]
#[test]
fn hardware_routes() {
    use std::os::unix::fs::PermissionsExt;
    let d = std::env::temp_dir().join(format!("ff10hw-{}", std::process::id()));
    fs::create_dir(&d).unwrap();
    fs::write(d.join("i.mp4"), b"stub").unwrap();
    let tool = d.join("ffmpeg");
    fs::write(
        &tool,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" >args\nfor last do :; done\n: > \"$last\"\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(tool, fs::Permissions::from_mode(0o700)).unwrap();
    for vendor in ["amf", "nvenc", "qsv"] {
        for (prefix, codec) in [("", "h264"), ("hevc-", "hevc")] {
            let o = Command::new(env!("CARGO_BIN_EXE_ff"))
                .current_dir(&d)
                .env("PATH", &d)
                .args([&format!("{prefix}{vendor}-ffmpeg"), "i.mp4", "o.mp4"])
                .output()
                .unwrap();
            assert!(!o.status.success());
            let args = fs::read_to_string(d.join("args")).unwrap();
            assert!(args.contains(&format!("-c:v\n{codec}_{vendor}\n")));
            assert_eq!(args.contains("hvc1"), codec == "hevc");
            assert!(!d.join("o.mp4").exists());
        }
    }
    fs::remove_dir_all(d).unwrap();
}
fn reference(dir: &Path, file: &str, args: &[&str]) -> Vec<u8> {
    let o = Command::new("ffmpeg")
        .current_dir(dir)
        .args(["-v", "error", "-xerror", "-i", file])
        .args(args)
        .arg("-")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!o.stdout.is_empty());
    o.stdout
}
#[test]
#[ignore = "uses FFmpeg for fixture and reference"]
fn ts_b_frames_with_audio() {
    let d = std::env::temp_dir().join(format!("ff10ts-{}", std::process::id()));
    fs::create_dir(&d).unwrap();
    assert!(
        Command::new("ffmpeg")
            .current_dir(&d)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x96:rate=25",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=400:sample_rate=48000",
                "-t",
                "2",
                "-c:v",
                "libx264",
                "-bf",
                "3",
                "-c:a",
                "aac",
                "i.mp4"
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(env!("CARGO_BIN_EXE_ff"))
            .current_dir(&d)
            .env("PATH", "")
            .args(["ts", "i.mp4", "o.ts"])
            .status()
            .unwrap()
            .success()
    );
    for args in [
        &["-an", "-fps_mode", "passthrough", "-f", "rawvideo"][..],
        &["-vn", "-c:a", "copy", "-f", "adts"][..],
    ] {
        assert!(reference(&d, "i.mp4", args) == reference(&d, "o.ts", args));
    }
    fs::remove_dir_all(d).unwrap();
}
