//! Native MP4 operations with an explicit external remux option.

use std::{
    fs::{self, File},
    io::{self, BufReader, Error, ErrorKind},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU32, Ordering},
};

const MAX_SIDE: u32 = 8192;
const MAX_PIXELS: u64 = 16_777_216;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    /// Rewrites the MP4 natively, without `ffmpeg`.
    Remux,
    /// Copies every audio and video stream into a new MP4 through `ffmpeg`.
    RemuxFfmpeg,
    /// Re-encodes H.264 video and preserves optional AAC.
    Transcode,
    /// Transcodes the first video stream with a horizontal mirror.
    Hflip,
    /// Transcodes the half-open millisecond range, scaled and in grayscale.
    Edit {
        start_ms: u64,
        end_ms: u64,
        width: u32,
        height: u32,
    },
    /// Inverts the colors of the first video stream at a constant frame rate.
    Invert { fps: u32, gpu: bool },
}

/// Runs `op` on the MP4 at `input`. Never overwrites `output`.
pub fn process(input: &Path, output: &Path, op: Operation) -> io::Result<()> {
    validate_params(op)?;
    let input = input
        .canonicalize()
        .map_err(|error| context("cannot open input", error))?;
    let info = File::open(&input)
        .and_then(|file| crate::mp4::probe(BufReader::new(file)))
        .map_err(|error| context("invalid input", error))?;
    validate_range(op, info.duration_ms)?;
    publish(output, |partial| match op {
        Operation::Remux => crate::mp4::remux::write(&input, partial),
        Operation::Invert { fps, gpu } => crate::frames::process(&input, partial, &info, fps, gpu),
        Operation::RemuxFfmpeg => run(remux_command(&input, partial)),
        Operation::Transcode | Operation::Hflip => crate::encode::convert(
            BufReader::new(File::open(&input)?),
            File::create_new(partial)?,
            crate::encode::ConvertOptions {
                flip: op == Operation::Hflip,
                ..Default::default()
            },
            |_, _| Ok(()),
        ),
        Operation::Edit {
            start_ms,
            end_ms,
            width,
            height,
        } => crate::mp4::edit_filtered(
            BufReader::new(File::open(&input)?),
            File::create_new(partial)?,
            crate::mp4::EditOptions {
                start_ms,
                end_ms,
                width,
                height,
                flip: false,
                gray: true,
            },
            crate::mp4::Filters {
                sampling: crate::mp4::Sampling::Bilinear,
                ..Default::default()
            },
        ),
    })
}

fn validate_params(op: Operation) -> io::Result<()> {
    if let Operation::Invert { fps, .. } = op
        && !(1..=120).contains(&fps)
    {
        return Err(Error::new(ErrorKind::InvalidInput, "fps must be 1..=120"));
    }
    let Operation::Edit { width, height, .. } = op else {
        return Ok(());
    };
    let is_valid_side = |side: u32| side != 0 && side.is_multiple_of(2) && side <= MAX_SIDE;
    if is_valid_side(width)
        && is_valid_side(height)
        && u64::from(width) * u64::from(height) <= MAX_PIXELS
    {
        return Ok(());
    }
    Err(Error::new(
        ErrorKind::InvalidInput,
        format!("width and height must be even, 2..={MAX_SIDE}, at most {MAX_PIXELS} pixels"),
    ))
}

fn validate_range(op: Operation, duration_ms: u64) -> io::Result<()> {
    match op {
        Operation::Edit {
            start_ms, end_ms, ..
        } if start_ms >= end_ms || end_ms > duration_ms => Err(Error::new(
            ErrorKind::InvalidInput,
            format!("edit range must satisfy start < end <= {duration_ms} ms"),
        )),
        _ => Ok(()),
    }
}

/// Both paths must be absolute so that ffmpeg cannot read them as options or protocols.
fn remux_command(input: &Path, output: &Path) -> Command {
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-nostdin",
        "-n",
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-f",
        "mov",
        "-i",
    ])
    .arg(input)
    .args(["-map", "0:v?", "-map", "0:a?", "-c", "copy", "-f", "mp4"])
    .arg(output);
    cmd
}

fn run(mut command: Command) -> io::Result<()> {
    let result = command
        .output()
        .map_err(|error| context("cannot run ffmpeg (is it on PATH?)", error))?;
    if result.status.success() {
        return Ok(());
    }
    Err(Error::other(format!(
        "ffmpeg failed ({}): {}",
        result.status,
        String::from_utf8_lossy(&result.stderr).trim()
    )))
}

/// Lets `produce` write into a private directory beside `output`, then hard links the
/// finished file into place. Linking fails, rather than replaces, if `output` exists.
pub(crate) fn publish(
    output: &Path,
    produce: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let name = output
        .file_name()
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "output must name a file"))?;
    let parent = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|error| context("cannot open output directory", error))?;
    let target = parent.join(name);
    // Fails early; `hard_link` below is what closes the race.
    if target.symlink_metadata().is_ok() {
        return Err(Error::new(
            ErrorKind::AlreadyExists,
            "output already exists",
        ));
    }
    let temp = TempDir::new(&parent)?;
    let partial = temp.0.join("partial.mp4");
    produce(&partial)?;
    fs::hard_link(&partial, &target).map_err(|error| context("cannot create output", error))
}

/// A directory only the current user can enter, removed with its contents on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(parent: &Path) -> io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        #[cfg(unix)]
        let mut builder = fs::DirBuilder::new();
        #[cfg(not(unix))]
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(".ff-{}-{id}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                // Left over from an earlier process with the same id: try the next name.
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(context("cannot create temporary directory", error)),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("ff: could not remove temporary directory: {error}");
        }
    }
}

fn context(what: &str, error: io::Error) -> io::Error {
    Error::new(error.kind(), format!("{what}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line() -> String {
        let command = remux_command(Path::new("/in.mp4"), Path::new("/out.mp4"));
        let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy()).collect();
        args.join(" ")
    }

    fn edit(start_ms: u64, end_ms: u64, width: u32, height: u32) -> Operation {
        Operation::Edit {
            start_ms,
            end_ms,
            width,
            height,
        }
    }

    /// A fresh directory that is removed on drop.
    fn scratch() -> TempDir {
        TempDir::new(&std::env::temp_dir()).unwrap()
    }

    fn entries(dir: &Path) -> usize {
        fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn remux_ffmpeg_copies_all_audio_and_video_from_a_local_mov() {
        assert_eq!(
            line(),
            "-nostdin -n -v error -protocol_whitelist file -f mov -i /in.mp4 \
             -map 0:v? -map 0:a? -c copy -f mp4 /out.mp4"
        );
    }

    #[test]
    fn edit_rejects_a_range_with_no_video_frames() {
        let dir = scratch();
        let input = dir.0.join("in.mp4");
        let output = dir.0.join("out.mp4");
        crate::encode::encode(
            &vec![128; 160 * 90 * 3 / 2 * 50][..],
            File::create_new(&input).unwrap(),
            160,
            90,
            25,
        )
        .unwrap();
        let error = process(&input, &output, edit(1999, 2000, 160, 90)).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("empty or out-of-bounds edit interval"),
            "{error}"
        );
        assert!(!output.exists());
    }

    #[test]
    fn rejects_bad_dimensions() {
        for (w, h) in [
            (0, 2),
            (2, 0),
            (3, 2),
            (2, 3),
            (8194, 2),
            (2, 8194),
            (8192, 2050),
        ] {
            assert!(validate_params(edit(0, 1, w, h)).is_err(), "{w}x{h}");
        }
        for (w, h) in [(2, 2), (8192, 2048), (4096, 4096)] {
            assert!(validate_params(edit(0, 1, w, h)).is_ok(), "{w}x{h}");
        }
    }

    #[test]
    fn invert_fps_must_be_within_1_to_120() {
        for gpu in [false, true] {
            for fps in [0, 121, u32::MAX] {
                assert!(
                    validate_params(Operation::Invert { fps, gpu }).is_err(),
                    "{fps}"
                );
            }
            for fps in [1, 120] {
                assert!(
                    validate_params(Operation::Invert { fps, gpu }).is_ok(),
                    "{fps}"
                );
            }
        }
    }

    #[test]
    fn range_must_be_non_empty_and_within_duration() {
        assert!(validate_range(edit(0, 1000, 2, 2), 1000).is_ok());
        for (start, end) in [(5, 5), (6, 5), (0, 1001)] {
            let result = validate_range(edit(start, end, 2, 2), 1000);
            assert!(result.is_err(), "{start}..{end}");
        }
        assert!(validate_range(Operation::Remux, 0).is_ok());
    }

    #[test]
    fn publish_links_the_finished_file_and_removes_the_temp_directory() {
        let dir = scratch();
        let output = dir.0.join("out.mp4");
        publish(&output, |partial| fs::write(partial, b"done")).unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"done");
        assert_eq!(entries(&dir.0), 1);
    }

    #[test]
    fn publish_cleans_up_after_failure() {
        let dir = scratch();
        let result = publish(&dir.0.join("out.mp4"), |partial| {
            fs::write(partial, b"half")?;
            Err(Error::other("boom"))
        });
        assert_eq!(result.unwrap_err().to_string(), "boom");
        assert_eq!(entries(&dir.0), 0);
    }

    #[test]
    fn publish_never_overwrites_an_existing_output() {
        let dir = scratch();
        let output = dir.0.join("out.mp4");
        fs::write(&output, b"keep").unwrap();
        let error = publish(&output, |_| panic!("must not run")).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&output).unwrap(), b"keep");
    }

    #[test]
    fn publish_never_overwrites_an_output_created_while_encoding() {
        let dir = scratch();
        let output = dir.0.join("out.mp4");
        let result = publish(&output, |partial| {
            fs::write(&output, b"keep")?;
            fs::write(partial, b"new")
        });
        assert_eq!(result.unwrap_err().kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&output).unwrap(), b"keep");
        assert_eq!(entries(&dir.0), 1);
    }

    #[test]
    fn process_rejects_invalid_input_without_creating_output() {
        let dir = scratch();
        let (input, output) = (dir.0.join("in.mp4"), dir.0.join("out.mp4"));
        fs::write(&input, b"not a movie").unwrap();
        assert!(process(&input, &output, Operation::Remux).is_err());
        assert_eq!(entries(&dir.0), 1);
    }
}
