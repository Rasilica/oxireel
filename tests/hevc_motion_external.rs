use std::{fs, process::Command};

const FRAME_LEN: usize = 320 * 180 * 3 / 2;
const FRAMES: usize = 73;
const GOP: usize = 30;

#[test]
#[ignore = "requires FFmpeg with libx264"]
fn hevc_motion_keeps_audio_and_bounds_error_per_gop() {
    let dir = std::env::temp_dir().join(format!("ff-hevc-motion-qa-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let run = |tool: &str, args: &[&str]| {
        let mut cmd = Command::new(tool);
        if tool != "ffmpeg" {
            cmd.env("PATH", "");
        }
        let result = cmd.current_dir(&dir).args(args).output().unwrap();
        assert!(
            result.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&result.stderr)
        );
        result.stdout
    };
    run(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=2.92",
            "-f",
            "lavfi",
            "-i",
            "sine=r=48000:d=2.92",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libx264",
            "-g",
            "30",
            "-sc_threshold",
            "0",
            "-c:a",
            "aac",
            "in.mp4",
        ],
    );
    let ff = env!("CARGO_BIN_EXE_ff");
    run(ff, &["hevc-mp4", "in.mp4", "base.mp4", "28"]);
    run(
        ff,
        &["hevc-mp4", "in.mp4", "trial.mp4", "28", "motion", "3"],
    );
    let size = |name: &str| fs::metadata(dir.join(name)).unwrap().len();
    // This moving pattern admits a smaller candidate. A no-op fallback
    // would otherwise pass the error and audio checks.
    assert!(size("trial.mp4") < size("base.mp4"));
    run(
        ff,
        &["hevc-mp4", "in.mp4", "serial.mp4", "28", "motion", "1"],
    );
    let read = |name: &str| fs::read(dir.join(name)).unwrap();
    assert!(read("trial.mp4") == read("serial.mp4"));
    let audio = |name: &str| {
        run(
            "ffmpeg",
            &[
                "-v", "error", "-i", name, "-map", "0:a", "-c", "copy", "-f", "adts", "-",
            ],
        )
    };
    let source_audio = audio("in.mp4");
    assert!(!source_audio.is_empty());
    assert!(audio("trial.mp4") == source_audio);
    let decode = |name: &str| {
        let bytes = run(
            "ffmpeg",
            &[
                "-v",
                "error",
                "-xerror",
                "-i",
                name,
                "-an",
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "yuv420p",
                "-f",
                "rawvideo",
                "-",
            ],
        );
        assert_eq!(bytes.len(), FRAME_LEN * FRAMES, "{name}");
        bytes
    };
    let original = decode("in.mp4");
    let chunk_errors = |decoded: &[u8]| {
        decoded
            .chunks(GOP * FRAME_LEN)
            .zip(original.chunks(GOP * FRAME_LEN))
            .map(|(a, b)| {
                a.iter()
                    .zip(b)
                    .map(|(x, y)| u64::from(x.abs_diff(*y)).pow(2))
                    .sum::<u64>()
            })
            .collect::<Vec<_>>()
    };
    let base_errors = chunk_errors(&decode("base.mp4"));
    let trial_errors = chunk_errors(&decode("trial.mp4"));
    assert_eq!(base_errors.len(), 3);
    assert_eq!(trial_errors.len(), base_errors.len());
    for (i, (t, b)) in trial_errors.iter().zip(&base_errors).enumerate() {
        assert!(t * 1000 <= b * 1023, "chunk {i}: trial {t} base {b}");
    }
    fs::remove_dir_all(dir).unwrap();
}
