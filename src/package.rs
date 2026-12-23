//! Package local AVC/AAC MP4 into a fresh VOD HLS or DASH directory.
use crate::mp4;
use std::{
    fs::{self, File},
    io::{self, BufReader, Error, ErrorKind},
    path::Path,
    process::Command,
};

fn command(input: &Path, directory: &Path, dash: bool) -> Command {
    let mut cmd = Command::new("ffmpeg");
    cmd.current_dir(directory)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-xerror",
            "-n",
            "-protocol_whitelist",
            "file",
            "-f",
            "mov",
            "-enable_drefs",
            "0",
            "-i",
        ])
        .arg(input)
        .args(["-map", "0:v:0", "-map", "0:a:0?", "-c", "copy"]);
    if dash {
        cmd.args([
            "-f",
            "dash",
            "-seg_duration",
            "2",
            "-use_template",
            "1",
            "-use_timeline",
            "1",
            "index.mpd",
        ]);
    } else {
        cmd.args([
            "-f",
            "hls",
            "-hls_time",
            "2",
            "-hls_playlist_type",
            "vod",
            "-hls_flags",
            "independent_segments",
            "-hls_segment_filename",
            "segment_%05d.ts",
            "index.m3u8",
        ]);
    }
    cmd
}

pub(crate) fn in_new_directory(
    output: &Path,
    run: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    fs::create_dir(output)?;
    let result = output.canonicalize().and_then(|path| run(&path));
    if let Err(error) = result {
        if let Err(cleanup) = fs::remove_dir_all(output) {
            return Err(Error::new(
                error.kind(),
                format!("{error}; failed to clean output: {cleanup}"),
            ));
        }
        return Err(error);
    }
    Ok(())
}

/// Copy the first AVC video and optional AAC audio track to a new output directory.
/// Segments target two seconds and start at existing video keyframes; their actual
/// duration depends on source keyframe spacing. Fragmented MP4 is not supported.
pub fn package(input: &Path, output: &Path, dash: bool) -> io::Result<()> {
    let input = input.canonicalize()?;
    if !fs::metadata(&input)?.is_file() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "expected a regular MP4 file",
        ));
    }
    let file = File::open(&input)?;
    if !file.metadata()?.is_file() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "expected a regular MP4 file",
        ));
    }
    let info = mp4::probe(BufReader::new(file))?;
    let video = info.tracks.iter().find(|track| track.kind == "video");
    let audio = info.tracks.iter().find(|track| track.kind == "audio");
    if !video.is_some_and(|track| track.codec == "avc1")
        || audio.is_some_and(|track| track.codec != "mp4a")
    {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "expected AVC video and optional AAC audio",
        ));
    }
    in_new_directory(output, |directory| {
        let status = command(&input, directory, dash).status()?;
        if status.success() {
            Ok(())
        } else {
            Err(Error::other(format!("ffmpeg exited with {status}")))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::OsStr,
        sync::atomic::{AtomicUsize, Ordering},
    };

    static NEXT: AtomicUsize = AtomicUsize::new(0);
    struct Temp(std::path::PathBuf);
    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "ff-package-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn command_limits_input_and_sets_vod_options() {
        for dash in [false, true] {
            let cmd = command(Path::new("/input.mp4"), Path::new("/out"), dash);
            let args: Vec<_> = cmd.get_args().collect();
            let contains = |s: &str| args.contains(&OsStr::new(s));
            assert!(contains("-protocol_whitelist") && contains("file"));
            assert!(contains("-f") && contains("mov") && contains("copy"));
            if dash {
                assert!(contains("-seg_duration") && contains("index.mpd"));
            } else {
                assert!(contains("-hls_time") && contains("vod") && contains("index.m3u8"));
            }
        }
    }

    #[test]
    fn output_is_fresh_and_failure_is_cleaned_up() {
        let temp = Temp::new();
        let output = temp.0.join("result");
        let err = in_new_directory(&output, |dir| {
            std::fs::write(dir.join("partial"), b"partial")?;
            Err(io::Error::other("failed"))
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "failed");
        assert!(!output.exists());
        std::fs::create_dir(&output).unwrap();
        std::fs::write(output.join("keep"), b"keep").unwrap();
        assert_eq!(
            in_new_directory(&output, |_| Ok(())).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(output.join("keep")).unwrap(), b"keep");
    }

    #[test]
    fn rejects_invalid_input_without_creating_output() {
        let temp = Temp::new();
        let input = temp.0.join("bad.mp4");
        let output = temp.0.join("out");
        std::fs::write(&input, b"not an mp4").unwrap();
        assert!(package(&input, &output, false).is_err());
        assert!(!output.exists());
        assert!(package(&temp.0, &output, false).is_err());
        assert!(!output.exists());
    }

    #[test]
    #[ignore = "requires ffmpeg with libx264 and AAC"]
    fn ffmpeg_packages_hls_and_dash() {
        let temp = Temp::new();
        let input = temp.0.join("input.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x64:rate=25:duration=5",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=5",
                "-c:v",
                "libx264",
                "-g",
                "50",
                "-sc_threshold",
                "0",
                "-c:a",
                "aac",
            ])
            .arg(&input)
            .status()
            .unwrap();
        assert!(status.success());
        for (dash, manifest) in [(false, "index.m3u8"), (true, "index.mpd")] {
            let output = temp.0.join(if dash { "dash" } else { "hls" });
            package(&input, &output, dash).unwrap();
            let text = std::fs::read_to_string(output.join(manifest)).unwrap();
            if dash {
                assert!(
                    text.contains("<MPD")
                        && text.contains("video/mp4")
                        && text.contains("audio/mp4")
                );
                assert!(
                    text.contains("init-stream$RepresentationID$.m4s")
                        && text.contains("chunk-stream$RepresentationID$-$Number%05d$.m4s")
                );
                for id in 0..2 {
                    let mut bytes =
                        std::fs::read(output.join(format!("init-stream{id}.m4s"))).unwrap();
                    let mut n = 1;
                    loop {
                        let chunk = output.join(format!("chunk-stream{id}-{n:05}.m4s"));
                        if !chunk.try_exists().unwrap() {
                            break;
                        }
                        bytes.extend(std::fs::read(chunk).unwrap());
                        n += 1;
                    }
                    assert!(n >= 4);
                    let file = output.join(format!("track{id}.mp4"));
                    std::fs::write(&file, bytes).unwrap();
                    let decoded = Command::new("ffmpeg")
                        .args(["-v", "error", "-xerror", "-i"])
                        .arg(file)
                        .args([
                            "-map",
                            if id == 0 { "0:v" } else { "0:a" },
                            "-f",
                            "framemd5",
                            "-",
                        ])
                        .output()
                        .unwrap();
                    assert!(decoded.status.success());
                    let frames = decoded
                        .stdout
                        .split(|&b| b == b'\n')
                        .filter(|line| line.starts_with(b"0,"))
                        .count();
                    if id == 0 {
                        assert_eq!(frames, 125)
                    } else {
                        assert!(frames >= 215)
                    }
                }
                let formats = Command::new("ffmpeg")
                    .args(["-hide_banner", "-demuxers"])
                    .output()
                    .unwrap();
                if !String::from_utf8_lossy(&formats.stdout)
                    .lines()
                    .any(|l| l.split_whitespace().nth(1) == Some("dash"))
                {
                    continue;
                }
            } else {
                assert!(text.contains("#EXT-X-ENDLIST"));
            }
            let status = Command::new("ffmpeg")
                .current_dir(&output)
                .args([
                    "-v", "error", "-xerror", "-i", manifest, "-map", "0:v:0", "-map", "0:a:0",
                    "-f", "null", "-",
                ])
                .status()
                .unwrap();
            assert!(status.success());
        }
    }
}
