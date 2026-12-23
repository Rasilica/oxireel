//! `convert` for MKV and WebM on soundtracks that cannot be copied and on irregular frame times.
//! FFmpeg builds each input. oxireel then runs with an empty PATH.
use std::{fs, path::Path, process::Command};

const FRAMES_PER_MS: usize = 48;
const VIDEO_MS: usize = 2000;

fn ffmpeg(dir: &Path, args: &str) {
    let status = Command::new("ffmpeg")
        .current_dir(dir)
        .args(["-nostdin", "-v", "error"])
        .args(args.split_whitespace())
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg {args}");
}

fn oxireel(dir: &Path, args: &[&str]) -> Result<(), String> {
    let out = Command::new(env!("CARGO_BIN_EXE_oxireel"))
        .current_dir(dir)
        .env("PATH", "")
        .args(args)
        .output()
        .unwrap();
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).into_owned())
}

/// Start and end of the part of the left channel that is louder than -26 dB, in milliseconds.
fn loud(pcm: &[u8]) -> (usize, usize) {
    const LOUD: u16 = i16::MAX as u16 / 20;
    let frames = pcm.as_chunks::<4>().0;
    let is_loud = |f: &[u8; 4]| i16::from_le_bytes([f[0], f[1]]).unsigned_abs() > LOUD;
    let first = frames.iter().position(is_loud).unwrap();
    let last = frames.iter().rposition(is_loud).unwrap();
    (first / FRAMES_PER_MS, last / FRAMES_PER_MS)
}

#[test]
#[ignore = "uses FFmpeg to generate inputs"]
fn sound_keeps_its_time_and_lasts_as_long_as_the_video() {
    let dir = std::env::temp_dir().join(format!("oxireel-import-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    // A tone from 1.0 to 1.1 seconds in the middle channel or in both.
    let tone = |seconds: &str| {
        format!("-f lavfi -i aevalsrc=0.5*sin(2764*t)*between(t\\,1\\,1.1):s=48000:d={seconds}")
    };
    let video = "-f lavfi -i testsrc2=s=96x64:r=25:d=2";
    let encode = "-map 0:v -map 1:a -c:v libx264 -c:a";
    for (name, audio, codec, start) in [
        ("ac3", tone("2"), "ac3", 1000),
        ("ac3-stereo", tone("2"), "ac3 -ac 2", 1000),
        ("ac3-surround", tone("2"), "ac3 -ac 6", 1000),
        ("ac3-slow", tone("2"), "ac3 -ar 44100", 1000),
        (
            "ac3-late",
            format!("-itsoffset 0.5 {}", tone("2")),
            "ac3",
            1500,
        ),
        ("ac3-short", tone("1.2"), "ac3", 1000),
        ("ac3-long", tone("4"), "ac3", 1000),
        ("eac3", tone("2"), "eac3", 1000),
        (
            "aac-late",
            format!("-itsoffset 0.5 {}", tone("2")),
            "aac",
            1500,
        ),
        ("aac-short", tone("1.2"), "aac", 1000),
        (
            "opus-late",
            format!("-itsoffset 0.5 {}", tone("2")),
            "libopus",
            1500,
        ),
        ("opus-short", tone("1.2"), "libopus", 1000),
    ] {
        ffmpeg(
            &dir,
            &format!("{video} {audio} {encode} {codec} {name}.mkv"),
        );
        oxireel(
            &dir,
            &["convert", &format!("{name}.mkv"), &format!("{name}.mp4")],
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        oxireel(
            &dir,
            &[
                "decode-audio",
                &format!("{name}.mp4"),
                &format!("{name}.pcm"),
            ],
        )
        .unwrap();
        let pcm = fs::read(dir.join(format!("{name}.pcm"))).unwrap();
        assert_eq!(pcm.len(), VIDEO_MS * FRAMES_PER_MS * 4, "{name}");
        let (first, last) = loud(&pcm);
        assert!(first.abs_diff(start) <= 5, "{name}: {first}");
        assert!(last.abs_diff(start + 100) <= 5, "{name}: {last}");
    }
    ffmpeg(
        &dir,
        &format!("{video} {} {encode} flac flac.mkv", tone("2")),
    );
    let error = oxireel(&dir, &["convert", "flac.mkv", "flac.mp4"]).unwrap_err();
    assert!(error.contains("use mute"), "{error}");
    assert!(!dir.join("flac.mp4").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "uses FFmpeg to generate inputs"]
fn missing_pictures_do_not_shift_later_ones() {
    const FRAME_BYTES: usize = 96 * 64 * 3 / 2;
    let dir = std::env::temp_dir().join(format!("oxireel-import-gap-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    // Pictures 10 to 24 and the last 5 of 50 are missing. White pictures 25 to 27 come with a tone.
    let video = "-f lavfi -i color=black:s=96x64:r=25:d=2,\
                 drawbox=c=white:t=fill:enable=between(t\\,0.99\\,1.09),\
                 select=not(between(n\\,10\\,24))*lt(n\\,45)";
    let audio = "-f lavfi -i aevalsrc=0.5*sin(2764*t)*between(t\\,1\\,1.1):s=48000:d=2";
    for (name, codec) in [
        ("h264", "libx264 -bf 2"),
        ("vp8", "libvpx"),
        #[cfg(feature = "webm")]
        ("vp9", "libvpx-vp9"),
    ] {
        ffmpeg(
            &dir,
            &format!("{video} {audio} -fps_mode passthrough -c:v {codec} -c:a ac3 {name}.mkv"),
        );
        let [mkv, mp4, yuv, pcm] =
            ["mkv", "mp4", "yuv", "pcm"].map(|kind| format!("{name}.{kind}"));
        for args in [
            &["convert", &mkv, &mp4][..],
            &["decode", &mp4, &yuv, "0"],
            &["decode-audio", &mp4, &pcm],
        ] {
            oxireel(&dir, args).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        let pictures = fs::read(dir.join(yuv)).unwrap();
        let white: Vec<_> = pictures.chunks(FRAME_BYTES).map(|p| p[0] > 128).collect();
        let expected: Vec<_> = (0..50).map(|i| (25..28).contains(&i)).collect();
        assert_eq!(white, expected, "{name}");
        let pcm = fs::read(dir.join(pcm)).unwrap();
        assert_eq!(pcm.len(), VIDEO_MS * FRAMES_PER_MS * 4, "{name}");
        assert!(loud(&pcm).0.abs_diff(1000) <= 5, "{name}");
    }
    fs::remove_dir_all(dir).unwrap();
}
