use std::io::{self, Error, ErrorKind, Read, Write};

/// Render interleaved 48 kHz stereo i16 PCM, truncating or padding to `frames`.
pub(super) fn render(
    mut input: impl Read,
    mut output: impl Write,
    frames: u64,
    volume: u32,
    fade_in: u64,
    fade_out: u64,
) -> io::Result<()> {
    if volume > 400 || fade_in.checked_add(fade_out).is_none_or(|n| n > frames) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "invalid volume or fade length",
        ));
    }

    let mut buffer = [0u8; 8192];
    let mut position = 0u64;
    let mut eof = false;
    while position < frames {
        let count = (frames - position).min((buffer.len() / 4) as u64) as usize;
        let size = count * 4;
        let mut filled = 0;
        while filled < size && !eof {
            match input.read(&mut buffer[filled..size]) {
                Ok(0) => eof = true,
                Ok(n) => filled += n,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        if filled % 4 != 0 {
            return Err(Error::new(
                ErrorKind::UnexpectedEof,
                "incomplete stereo PCM frame",
            ));
        }
        buffer[filled..size].fill(0);
        for (offset, frame) in buffer[..size].as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let index = position + offset as u64;
            let (numerator, denominator) = if index < fade_in {
                (index, fade_in.saturating_sub(1).max(1))
            } else if index >= frames - fade_out {
                (frames - 1 - index, fade_out.saturating_sub(1).max(1))
            } else {
                (1, 1)
            };
            for channel in frame.as_chunks_mut::<2>().0 {
                let sample = i128::from(i16::from_le_bytes([channel[0], channel[1]]));
                let scaled = sample * i128::from(volume) * i128::from(numerator)
                    / (100 * i128::from(denominator));
                let clipped = scaled.clamp(i128::from(i16::MIN), i128::from(i16::MAX)) as i16;
                channel.copy_from_slice(&clipped.to_le_bytes());
            }
        }
        output.write_all(&buffer[..size])?;
        position += count as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::render;
    use std::io::{self, Read};

    fn bytes(frames: &[(i16, i16)]) -> Vec<u8> {
        frames
            .iter()
            .flat_map(|(l, r)| l.to_le_bytes().into_iter().chain(r.to_le_bytes()))
            .collect()
    }

    fn samples(data: &[u8]) -> Vec<(i16, i16)> {
        data.as_chunks::<4>()
            .0
            .iter()
            .map(|b| {
                (
                    i16::from_le_bytes([b[0], b[1]]),
                    i16::from_le_bytes([b[2], b[3]]),
                )
            })
            .collect()
    }

    #[test]
    fn trims_and_pads_stereo_frames() {
        let input = bytes(&[(1, -1), (2, -2), (3, -3)]);
        let mut output = Vec::new();
        render(&input[..], &mut output, 2, 100, 0, 0).unwrap();
        assert_eq!(samples(&output), [(1, -1), (2, -2)]);
        output.clear();
        render(&input[..], &mut output, 5, 100, 0, 0).unwrap();
        assert_eq!(
            samples(&output),
            [(1, -1), (2, -2), (3, -3), (0, 0), (0, 0)]
        );
    }

    #[test]
    fn volume_clips_and_fades_reach_zero_at_edges() {
        let input = bytes(&[(20000, -20000); 8]);
        let mut output = Vec::new();
        render(&input[..], &mut output, 8, 200, 3, 3).unwrap();
        assert_eq!(
            samples(&output),
            [
                (0, 0),
                (20000, -20000),
                (32767, -32768),
                (32767, -32768),
                (32767, -32768),
                (32767, -32768),
                (20000, -20000),
                (0, 0)
            ]
        );
        output.clear();
        render(&input[..], &mut output, 2, 400, 1, 1).unwrap();
        assert_eq!(samples(&output), [(0, 0), (0, 0)]);
    }

    #[test]
    fn validates_parameters_and_incomplete_frames() {
        for (frames, volume, fade_in, fade_out) in
            [(4, 401, 0, 0), (4, 100, 3, 2), (u64::MAX, 100, u64::MAX, 1)]
        {
            let mut output = Vec::new();
            assert_eq!(
                render(&[][..], &mut output, frames, volume, fade_in, fade_out)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
            assert!(output.is_empty());
        }
        for count in 1..4 {
            assert_eq!(
                render(&[0u8; 4][..count], Vec::new(), 1, 100, 0, 0)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::UnexpectedEof
            );
        }
        // A partial frame beyond the requested trim is not consumed.
        render(&[0u8; 5][..], Vec::new(), 1, 100, 0, 0).unwrap();
    }

    struct ShortReads<'a>(&'a [u8]);
    impl Read for ShortReads<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.len().min(buf.len()).min(1);
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn streams_two_seconds_with_short_reads() {
        let input = bytes(&[(1234, -1234); 96_000]);
        let mut output = Vec::new();
        render(ShortReads(&input), &mut output, 96_000, 100, 0, 0).unwrap();
        assert_eq!(output, input);
    }
}
