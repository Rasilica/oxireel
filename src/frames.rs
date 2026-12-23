//! Streaming RGB frame inversion.

use std::fs::File;
use std::io::{self, Error, ErrorKind, Read, Write};
use std::path::Path;

const MAX_PIXELS: u64 = 16_777_216;

/// Inverts every channel in place. GPU errors are returned without CPU fallback.
pub fn invert(bytes: &mut [u8], gpu: bool) -> io::Result<()> {
    if gpu {
        crate::gpu::invert(bytes)
    } else {
        crate::bmp::invert_bytes(bytes);
        Ok(())
    }
}

fn dimensions(info: &crate::mp4::Info, fps: u32) -> io::Result<(u32, u32, usize)> {
    if !(1..=120).contains(&fps) {
        return Err(Error::new(ErrorKind::InvalidInput, "fps must be 1..=120"));
    }
    let video = info
        .tracks
        .iter()
        .find(|track| track.kind == "video")
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "missing video track"))?;
    let (width, height) = match (video.width, video.height) {
        (Some(w), Some(h))
            if w > 0
                && h > 0
                && w % 2 == 0
                && h % 2 == 0
                && u64::from(w) * u64::from(h) <= MAX_PIXELS =>
        {
            (w, h)
        }
        _ => {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "video dimensions must be positive and even, with at most 16777216 pixels",
            ));
        }
    };
    let size = usize::try_from(u64::from(width) * u64::from(height) * 3)
        .map_err(|_| Error::new(ErrorKind::InvalidInput, "frame too large"))?;
    Ok((width, height, size))
}

/// One reusable frame. The GPU variant lives in memory that Metal reads directly.
enum Frame {
    Cpu(Vec<u8>),
    Gpu(crate::gpu::Frame),
}

impl Frame {
    fn new(size: usize, gpu: bool) -> io::Result<Self> {
        if gpu {
            crate::gpu::Frame::new(size).map(Self::Gpu)
        } else {
            Ok(Self::Cpu(vec![0; size]))
        }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        match self {
            Self::Cpu(bytes) => bytes,
            Self::Gpu(frame) => frame.bytes_mut(),
        }
    }

    fn invert(&mut self) -> io::Result<()> {
        match self {
            Self::Cpu(bytes) => invert(bytes, false),
            Self::Gpu(frame) => frame.invert(),
        }
    }
}

/// Invert complete packed RGB frames from an input stream.
pub fn transfer(
    input: &mut impl Read,
    output: &mut impl Write,
    frame_size: usize,
    gpu: bool,
) -> io::Result<u64> {
    if frame_size == 0 {
        return Err(Error::new(ErrorKind::InvalidInput, "empty frame size"));
    }
    let mut frame = Frame::new(frame_size, gpu)?;
    let mut count = 0u64;
    loop {
        let bytes = frame.bytes_mut();
        let mut filled = 0;
        while filled < bytes.len() {
            match input.read(&mut bytes[filled..]) {
                Ok(0) if filled == 0 && count > 0 => return Ok(count),
                Ok(0) if filled == 0 => {
                    return Err(Error::new(ErrorKind::UnexpectedEof, "no video frames"));
                }
                Ok(0) => return Err(Error::new(ErrorKind::UnexpectedEof, "partial video frame")),
                Ok(n) => filled += n,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        frame.invert()?;
        output.write_all(frame.bytes_mut())?;
        count = count
            .checked_add(1)
            .ok_or_else(|| Error::other("too many frames"))?;
    }
}

/// Decodes, inverts and encodes frames into a fresh private staging path.
/// The caller provides canonical absolute paths and publishes the result on success.
pub fn process(
    input: &Path,
    output: &Path,
    info: &crate::mp4::Info,
    fps: u32,
    gpu: bool,
) -> io::Result<()> {
    dimensions(info, fps)?;
    let mut staging = None;
    crate::encode::render(
        io::BufReader::new(File::open(input)?),
        File::create_new(output)?,
        crate::encode::ConvertOptions {
            fps: Some(fps),
            ..Default::default()
        },
        |_, _| Ok(()),
        |_, w, h, data| {
            if staging.is_none() {
                staging = Some(Frame::new(data.len(), gpu)?);
            }
            let frame = staging
                .as_mut()
                .ok_or_else(|| Error::other("missing frame"))?;
            frame.bytes_mut().copy_from_slice(data);
            frame.invert()?;
            data.copy_from_slice(frame.bytes_mut());
            // Byte inversion is 255 - x. Limited-range luma and chroma use 251 and 256.
            let (y, uv) = data.split_at_mut((w * h) as usize);
            for v in y {
                *v = v.saturating_sub(4)
            }
            for v in uv {
                *v = v.saturating_add(1)
            }
            Ok(())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor, Read};

    struct Fragmented<R>(R);

    impl<R: Read> Read for Fragmented<R> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            let n = bytes.len().min(2);
            self.0.read(&mut bytes[..n])
        }
    }

    #[test]
    fn inverts_complete_frames_across_short_reads() {
        let input = [0, 1, 2, 3, 4, 5, 250, 251, 252, 253, 254, 255];
        let mut output = Vec::new();
        let count = transfer(&mut Fragmented(Cursor::new(input)), &mut output, 6, false).unwrap();
        assert_eq!(count, 2);
        assert_eq!(output, input.map(|byte| !byte));
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a Metal GPU"]
    fn gpu_transfer_matches_cpu_across_frames_and_short_reads() {
        for size in [1, 3, 5, 33, 4097] {
            let input: Vec<u8> = (0..size * 4).map(|i| (i % 251) as u8).collect();
            let (mut cpu, mut gpu) = (Vec::new(), Vec::new());
            transfer(&mut Cursor::new(&input), &mut cpu, size, false).unwrap();
            let mut short = Fragmented(Cursor::new(&input));
            assert_eq!(transfer(&mut short, &mut gpu, size, true).unwrap(), 4);
            assert_eq!(gpu, cpu, "frame size {size}");
        }
    }

    #[test]
    fn rejects_empty_and_partial_streams() {
        for input in [&[][..], &[1, 2, 3][..], &[1, 2, 3, 4, 5, 6, 7][..]] {
            let mut output = Vec::new();
            assert!(transfer(&mut Cursor::new(input), &mut output, 6, false).is_err());
        }
    }

    #[test]
    fn inversion_handles_empty_and_unaligned_buffers() {
        let mut bytes = [0, 127, 255, 42, 5];
        invert(&mut bytes, false).unwrap();
        assert_eq!(bytes, [255, 128, 0, 213, 250]);
        invert(&mut bytes, false).unwrap();
        assert_eq!(bytes, [0, 127, 255, 42, 5]);
        invert(&mut [], false).unwrap();
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn gpu_error_is_not_a_cpu_fallback() {
        let mut bytes = [1, 2, 3];
        assert!(invert(&mut bytes, true).is_err());
        assert_eq!(bytes, [1, 2, 3]);
    }

    #[test]
    fn validates_first_video_dimensions_and_rate() {
        let video = |width, height| crate::mp4::Track {
            kind: "video",
            codec: "avc1".into(),
            width: Some(width),
            height: Some(height),
        };
        let info = |width, height| crate::mp4::Info {
            duration_ms: 1000,
            tracks: vec![video(width, height)],
        };
        assert_eq!(dimensions(&info(4, 2), 30).unwrap(), (4, 2, 24));
        for (w, h) in [(0, 2), (3, 2), (2, 3), (8192, 2050)] {
            assert!(dimensions(&info(w, h), 30).is_err());
        }
        for fps in [0, 121] {
            assert!(dimensions(&info(4, 2), fps).is_err());
        }
        assert!(
            dimensions(
                &crate::mp4::Info {
                    duration_ms: 0,
                    tracks: vec![]
                },
                30
            )
            .is_err()
        );
    }
}
